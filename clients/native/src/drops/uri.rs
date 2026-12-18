//! A `text/uri-list` (RFC 2483) as file managers send it: local files only.
use std::path::PathBuf;

/// The local paths a URI list names. Comments, other schemes and other
/// hosts are skipped; percent escapes are decoded.
pub fn paths(list: &str) -> Vec<PathBuf> {
    list.lines()
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(local)
        .collect()
}

fn local(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file:///a` has no host; `file://localhost/a` names this computer.
    let path = match rest.find('/')? {
        0 => rest,
        at if &rest[..at] == "localhost" => &rest[at..],
        _ => return None,
    };
    let bytes = decode(path)?;
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_files_are_decoded_and_the_rest_skipped() {
        let list = "# from a file manager\r\nfile:///home/me/Kelp%20Street%207.cbz\r\nfile://localhost/srv/Moth%26Lantern.epub\r\nfile://other/x.cbz\r\nhttps://example.org/a.cbz\r\nfile:///bad%2\r\n";
        assert_eq!(
            paths(list),
            vec![
                PathBuf::from("/home/me/Kelp Street 7.cbz"),
                PathBuf::from("/srv/Moth&Lantern.epub"),
            ]
        );
    }
}
