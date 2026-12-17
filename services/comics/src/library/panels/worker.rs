use super::{classify, padded, RpcPanels};
use crate::db::catalog::{CatalogStore, ManifestRecord};
use anyhow::Result;
use panel_detect::{Detector, ReadingDirection};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};
use tracing::warn;

pub(crate) struct Worker(mpsc::Sender<String>);

impl Worker {
    pub(crate) fn start(catalog: Arc<CatalogStore>, root: PathBuf) -> Option<Self> {
        let models = PathBuf::from(std::env::var_os("COMICS_PANEL_MODELS")?);
        let (sender, queue) = mpsc::channel::<String>();
        let started = std::thread::Builder::new()
            .name("panel-detection".into())
            .spawn(move || {
                let mut detector = match load(&models) {
                    Ok(detector) => detector,
                    Err(error) => {
                        warn!(%error,"panel model unavailable");
                        return;
                    }
                };
                for id in queue {
                    if let Err(error) =
                        analyse(&catalog, &id, |src| detect(&mut detector, &root.join(src)))
                    {
                        warn!(%id,%error,"panel analysis failed");
                    }
                }
            });
        if let Err(error) = started {
            warn!(%error,"panel worker unavailable");
            return None;
        }
        Some(Self(sender))
    }

    pub(crate) fn schedule(&self, manifest: &ManifestRecord) {
        if manifest
            .pages
            .iter()
            .any(|p| matches!(p.panels, RpcPanels::NotAnalysed))
        {
            let _ = self.0.send(manifest.id.clone());
        }
    }
}

fn load(models: &Path) -> Result<Detector> {
    Detector::from_paths(&models.join("detector.onnx"), &models.join("orderer.onnx"))
}

fn detect(detector: &mut Detector, path: &Path) -> Result<RpcPanels> {
    let image = image::open(path)?;
    // Match the prototype’s 1216px JPEG input, not the served 1400px page.
    // Compression also affects the scores: without it c5 falls below trust.
    let image = if image.width() > 1216 {
        let resized = image.resize(1216, image.height(), image::imageops::FilterType::Lanczos3);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode_image(&resized)?;
        image::load_from_memory(&jpeg)?
    } else {
        image
    };
    let boxes = detector
        .detect(&image, ReadingDirection::Ltr, &Default::default())?
        .into_iter()
        .map(|panel| {
            let b = panel.bbox;
            (
                padded(
                    [b.x, b.y, b.w, b.h],
                    image.width() as f32,
                    image.height() as f32,
                ),
                panel.score,
            )
        })
        .collect::<Vec<_>>();
    Ok(classify(&boxes))
}

// Re-read when dequeued: another scan may have queued this book while we were working.
fn analyse(
    catalog: &CatalogStore,
    id: &str,
    mut detect: impl FnMut(&str) -> Result<RpcPanels>,
) -> Result<()> {
    let Some(mut manifest) = catalog.manifest(id)? else {
        return Ok(());
    };
    let mut changed = false;
    for page in &mut manifest.pages {
        if matches!(page.panels, RpcPanels::NotAnalysed) {
            match detect(&page.src) {
                Ok(panels) => {
                    page.panels = panels;
                    changed = true;
                }
                Err(error) => warn!(%id,page=page.page,%error,"panel detection failed"),
            }
        }
    }
    if changed {
        catalog.record_panels(&manifest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescan_reuses_published_analysis() {
        let root = std::env::temp_dir().join(format!("panels-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("issue.cbz");
        std::fs::write(&source, b"issue").unwrap();
        let book = crate::scan::scan_sources(&root).unwrap().comics.remove(0);
        let generation = crate::ingest::source_generation(&source).unwrap();
        let catalog = CatalogStore::open(root.join("catalog.json")).unwrap();
        let page = crate::model::Page {
            page: 1,
            source_page: 1,
            src: "1.jpg".into(),
            width: 100,
            height: 100,
            aspect: 1.,
            panels: Default::default(),
        };
        std::fs::write(root.join(&page.src), b"page").unwrap();
        let manifest = ManifestRecord::new(&book, generation, vec![page]).unwrap();
        catalog
            .record_ingest_success(book.clone(), manifest)
            .unwrap();
        analyse(&catalog, &book.id, |_| {
            Ok(classify(&[(padded([0., 0., 100., 100.], 100., 100.), 1.)]))
        })
        .unwrap();
        catalog.reconcile_scan(vec![book.clone()], &root).unwrap();
        analyse(&catalog, &book.id, |_| panic!("unchanged page")).unwrap();
        let manifest = catalog.manifest(&book.id).unwrap().unwrap();
        assert!(matches!(
            comics_rpc::RpcPage::from(manifest.pages[0].clone()).panels,
            RpcPanels::Trusted(_)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires COMICS_PANEL_MODELS and COMICS_FIXTURE_PAGES (reader cache pages directory)"]
    fn fixture_trust_matches_make_panels() {
        let mut detector = load(Path::new(&std::env::var("COMICS_PANEL_MODELS").unwrap())).unwrap();
        let pages = PathBuf::from(std::env::var_os("COMICS_FIXTURE_PAGES").unwrap());
        for (book, expected) in [
            ("3d73433b000d11d3", [false, false, false, true, true]),
            ("5a04b7047f9d9116", [false, false, true, true, true]),
            ("7c91838558f4f1a6", [false, false, true, true, true]),
        ] {
            let root = pages.join(book);
            let actual: Vec<_> = (2..=6)
                .map(|n| {
                    matches!(
                        detect(&mut detector, &root.join(format!("{n:04}.jpg"))).unwrap(),
                        RpcPanels::Trusted(_)
                    )
                })
                .collect();
            assert_eq!(actual, expected, "{book}");
        }
    }
}
