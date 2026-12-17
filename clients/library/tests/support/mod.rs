use comics_server::api::AppState;
use std::io::Write;
pub fn add_book(state: &AppState) {
    add_book_with(state, "");
}
/// A one-chapter EPUB with a unique final paragraph.
pub fn add_book_with(state: &AppState, html: &str) {
    // Beneath a configured EPUB root, kept for the server's lifetime.
    let root = state.cache_root.join("novels");
    std::fs::create_dir_all(&root).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(root.join("generated.epub")).unwrap());
    for (path, body) in [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="package.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "package.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">generated</dc:identifier><dc:title>Generated</dc:title><dc:creator>Writer</dc:creator><dc:language>en</dc:language><meta property="dcterms:modified">2020-01-01T00:00:00Z</meta></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="one" href="one.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="one"/></spine></package>"#,
        ),
        (
            "nav.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="one.xhtml">Section</a></li></ol></nav></body></html>"#,
        ),
        (
            "one.xhtml",
            &format!(
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>{}<p>{}</p></body></html>"#,
                html,
                root.display()
            ),
        ),
    ] {
        zip.start_file(
            path,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    comics_server::library::Library::new(
        root,
        state.cache_root.clone(),
        Default::default(),
        state.catalog.clone(),
        state.positions.clone(),
    )
    .refresh()
    .unwrap();
}
