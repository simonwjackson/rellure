#![allow(dead_code)]

use std::fs::File;
use std::io::{Cursor, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub struct SyntheticEpub {
    entries: Vec<(String, Vec<u8>)>,
}

impl SyntheticEpub {
    pub fn epub3(title: &str, author: &str, year: u32) -> Self {
        let package = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id" prefix="rendition: http://www.idpf.org/vocab/rendition/#">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="book-id">urn:uuid:synthetic-book</dc:identifier>
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:language>en</dc:language>
    <dc:date>{year}</dc:date>
    <meta property="dcterms:modified">2020-01-01T00:00:00Z</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="chapter-1" href="text/chapter-1.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover" href="images/cover.png" media-type="image/png" properties="cover-image"/>
  </manifest>
  <spine>
    <itemref idref="chapter-1"/>
  </spine>
</package>"#
        );
        Self {
            entries: vec![
                ("mimetype".into(), b"application/epub+zip".to_vec()),
                (
                    "META-INF/container.xml".into(),
                    br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OPS/package.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#
                        .to_vec(),
                ),
                ("OPS/package.opf".into(), package.into_bytes()),
                (
                    "OPS/nav.xhtml".into(),
                    br#"<?xml version="1.0"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="text/chapter-1.xhtml">Chapter One</a></li></ol></nav></body></html>"#
                        .to_vec(),
                ),
                (
                    "OPS/text/chapter-1.xhtml".into(),
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>First passage.</p></body></html>"#
                        .to_vec(),
                ),
                ("OPS/images/cover.png".into(), synthetic_png()),
            ],
        }
    }

    pub fn epub2(title: &str, author: &str, year: u32) -> Self {
        let package = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="book-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier id="book-id">urn:uuid:synthetic-epub2</dc:identifier>
    <dc:title>{title}</dc:title>
    <dc:creator opf:role="aut">{author}</dc:creator>
    <dc:language>en</dc:language>
    <dc:date>{year}</dc:date>
    <meta name="cover" content="cover"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="chapter-1" href="text/chapter-1.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover" href="images/cover.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx"><itemref idref="chapter-1"/></spine>
</package>"#
        );
        Self {
            entries: vec![
                ("mimetype".into(), b"application/epub+zip".to_vec()),
                (
                    "META-INF/container.xml".into(),
                    br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OPS/package.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
                ),
                ("OPS/package.opf".into(), package.into_bytes()),
                (
                    "OPS/toc.ncx".into(),
                    br#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><head><meta name="dtb:uid" content="urn:uuid:synthetic-epub2"/></head><docTitle><text>Synthetic</text></docTitle><navMap><navPoint id="chapter-1" playOrder="1"><navLabel><text>Chapter One</text></navLabel><content src="text/chapter-1.xhtml"/></navPoint></navMap></ncx>"#.to_vec(),
                ),
                (
                    "OPS/text/chapter-1.xhtml".into(),
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter One</title></head><body><h1>Chapter One</h1><p>First passage.</p></body></html>"#.to_vec(),
                ),
                ("OPS/images/cover.png".into(), synthetic_png()),
            ],
        }
    }

    pub fn without_year_and_cover(self, year: u32) -> Self {
        let package = self
            .entry("OPS/package.opf")
            .replace(&format!("    <dc:date>{year}</dc:date>\n"), "")
            .replace(
                "    <item id=\"cover\" href=\"images/cover.png\" media-type=\"image/png\" properties=\"cover-image\"/>\n",
                "",
            );
        self.replace_entry("OPS/package.opf", package)
            .without_entry("OPS/images/cover.png")
    }

    pub fn without_entry(mut self, path: &str) -> Self {
        self.entries.retain(|(name, _)| name != path);
        self
    }

    pub fn with_entry(mut self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.entries.push((path.into(), bytes.into()));
        self
    }

    pub fn replace_entry(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(name, _)| name == path) {
            *existing = bytes;
        } else {
            self.entries.push((path.to_string(), bytes));
        }
        self
    }

    pub fn replace_entry_with_directory(mut self, path: &str) -> Self {
        self.entries.retain(|(name, _)| name != path);
        self.entries.push((format!("{path}/"), Vec::new()));
        self
    }

    pub fn compiler_owned_path_collision(self, href: &str) -> Self {
        let package = self.entry("OPS/package.opf").replace(
            "</manifest>",
            &format!(
                "    <item id=\"collision\" href=\"../{href}\" media-type=\"image/png\"/>\n  </manifest>"
            ),
        );
        self.replace_entry("OPS/package.opf", package)
            .with_entry(href, synthetic_png())
    }

    pub fn reserved_image_name(self) -> Self {
        let image = self
            .entries
            .iter()
            .find(|(name, _)| name == "OPS/images/cover.png")
            .unwrap()
            .1
            .clone();
        let package = self.entry("OPS/package.opf").replace(
            "</manifest>",
            "    <item id=\"reserved-image\" href=\"images/reserved%23name%3F.png\" media-type=\"image/png\"/>\n  </manifest>",
        );
        self.replace_entry("OPS/package.opf", package)
            .with_entry("OPS/images/reserved#name?.png", image)
    }

    pub fn misleading_resource_extensions(mut self) -> Self {
        let package = self
            .entry("OPS/package.opf")
            .replace("text/chapter-1.xhtml", "text/chapter-1")
            .replace("images/cover.png", "images/cover.html");
        let navigation = self
            .entry("OPS/nav.xhtml")
            .replace("text/chapter-1.xhtml", "text/chapter-1");
        for (name, _) in &mut self.entries {
            if name == "OPS/text/chapter-1.xhtml" {
                *name = "OPS/text/chapter-1".to_string();
            } else if name == "OPS/images/cover.png" {
                *name = "OPS/images/cover.html".to_string();
            }
        }
        self.replace_entry("OPS/package.opf", package)
            .replace_entry("OPS/nav.xhtml", navigation)
    }

    pub fn grouped_navigation(self) -> Self {
        let navigation = self.entry("OPS/nav.xhtml").replace(
            "<ol><li><a href=\"text/chapter-1.xhtml\">Chapter One</a></li></ol>",
            "<ol><li><span>Part One</span><ol><li><a href=\"text/chapter-1.xhtml\">Chapter One</a></li></ol></li></ol>",
        );
        self.replace_entry("OPS/nav.xhtml", navigation)
    }

    pub fn disguised_dtd_package_rootfile(self) -> Self {
        let package =
            self.entry("OPS/package.opf")
                .replacen("<package", "<!DOCTYPE package>\n<package", 1);
        let container = br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OPS/package.opf" media-type="text/plain"/><rootfile full-path="OPS/hidden.dat" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec();
        self.replace_entry("META-INF/container.xml", container)
            .with_entry("OPS/hidden.dat", package.into_bytes())
    }

    pub fn disguised_dtd_navigation(mut self) -> Self {
        let package = self
            .entry("OPS/package.opf")
            .replace("nav.xhtml", "nav.dat");
        self.entries.retain(|(name, _)| name != "OPS/nav.xhtml");
        self.replace_entry("OPS/package.opf", package)
            .with_entry(
                "OPS/nav.dat",
                br#"<?xml version="1.0"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml"><body/></html>"#.to_vec(),
            )
    }

    pub fn without_title(self) -> Self {
        let package = self.entry("OPS/package.opf");
        let start = package.find("<dc:title>").unwrap();
        let end = package.find("</dc:title>").unwrap() + "</dc:title>".len();
        self.replace_entry(
            "OPS/package.opf",
            format!("{}{}", &package[..start], &package[end..]),
        )
    }

    pub fn malformed_html_reading_order(self) -> Self {
        self.reading_order_media_type("text/html").replace_entry(
            "OPS/text/chapter-1.xhtml",
            b"<!DOCTYPE html><html><body><h1>Chapter One<p>Recoverable prose".to_vec(),
        )
    }

    pub fn reading_order_media_type(self, media_type: &str) -> Self {
        let package = self.entry("OPS/package.opf").replace(
            "id=\"chapter-1\" href=\"text/chapter-1.xhtml\" media-type=\"application/xhtml+xml\"",
            &format!("id=\"chapter-1\" href=\"text/chapter-1.xhtml\" media-type=\"{media_type}\""),
        );
        self.replace_entry("OPS/package.opf", package)
    }

    pub fn fixed_layout(self) -> Self {
        let package = self
            .entry("OPS/package.opf")
            .replace(
                "<meta property=\"dcterms:modified\">",
                "<meta property=\"rendition:layout\">pre-paginated</meta>\n    <meta property=\"dcterms:modified\">",
            );
        self.replace_entry("OPS/package.opf", package)
    }

    pub fn fixed_layout_epub2(self) -> Self {
        let package = self.entry("OPS/package.opf").replace(
            "<meta name=\"cover\" content=\"cover\"/>",
            "<meta name=\"cover\" content=\"cover\"/>\n    <meta name=\"fixed-layout\" content=\"true\"/>",
        );
        self.replace_entry("OPS/package.opf", package)
    }

    pub fn obfuscated_font(self) -> Self {
        let package = self.entry("OPS/package.opf").replace(
            "</manifest>",
            "    <item id=\"font\" href=\"fonts/book.woff2\" media-type=\"font/woff2\"/>\n  </manifest>",
        );
        self.replace_entry("OPS/package.opf", package)
            .with_entry("OPS/fonts/book.woff2", b"obfuscated-font".to_vec())
            .with_entry(
                "META-INF/encryption.xml",
                br#"<?xml version="1.0"?><encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData><enc:EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/><enc:CipherData><enc:CipherReference URI="OPS/fonts/book.woff2"/></enc:CipherData></enc:EncryptedData></encryption>"#.to_vec(),
            )
    }

    pub fn encrypted_spine(self) -> Self {
        self.with_entry(
            "META-INF/encryption.xml",
            br#"<?xml version="1.0"?>
<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#">
  <enc:EncryptedData><enc:EncryptionMethod Algorithm="http://example.com/drm"/><enc:CipherData><enc:CipherReference URI="OPS/text/chapter-1.xhtml"/></enc:CipherData></enc:EncryptedData>
</encryption>"#
                .to_vec(),
        )
    }

    pub fn dtd_package(self) -> Self {
        let package = self.entry("OPS/package.opf");
        self.replace_entry(
            "OPS/package.opf",
            package.replacen(
                "<package",
                "<!DOCTYPE package [<!ENTITY publisher SYSTEM \"file:///etc/passwd\">]>\n<package",
                1,
            ),
        )
    }

    pub fn write_to(&self, path: &Path) {
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for (index, (name, bytes)) in self.entries.iter().enumerate() {
            let options = if index == 0 { stored } else { deflated };
            if name.ends_with('/') {
                writer.add_directory(name, options).unwrap();
            } else {
                writer.start_file(name, options).unwrap();
                writer.write_all(bytes).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    /// As `write_to`, with every entry stored: the archive's size depends
    /// only on the entries' lengths, so equal-length edits keep it.
    pub fn write_stored_to(&self, path: &Path) {
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in &self.entries {
            if name.ends_with('/') {
                writer.add_directory(name, stored).unwrap();
            } else {
                writer.start_file(name, stored).unwrap();
                writer.write_all(bytes).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn entry(&self, path: &str) -> String {
        let bytes = &self
            .entries
            .iter()
            .find(|(name, _)| name == path)
            .unwrap()
            .1;
        String::from_utf8(bytes.clone()).unwrap()
    }
}

fn synthetic_png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(2, 3, image::Rgba([32, 64, 96, 255]));
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

pub fn temp_directory(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "comics-epub-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
