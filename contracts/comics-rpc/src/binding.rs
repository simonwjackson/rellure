//! Content binding for replicated progress records.
//!
//! Item IDs hash a path, so two libraries can hold different files under one
//! ID. A progress record says which content it is about with
//! `contentVersion`: `b3:` and the first 32 lowercase hex digits of the
//! blake3 digest of the original source bytes. A record without it is
//! unbound (written before binding). This lives only in the record JSON,
//! never in public RPC structs, and is not exported to TypeScript.
use serde::{Deserialize, Serialize};

pub const CONTENT_VERSION_PREFIX: &str = "b3:";
const DIGITS: usize = 32;

/// A progress record value: the place, flattened, plus its binding.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct BoundRecord<T> {
    #[serde(flatten)]
    pub place: T,
    #[serde(
        rename = "contentVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub content_version: Option<String>,
}

fn hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The content version for a blake3 hex digest of at least 32 lowercase
/// digits.
pub fn content_version(digest: &str) -> Option<String> {
    let prefix = digest.get(..DIGITS)?;
    hex(prefix).then(|| format!("{CONTENT_VERSION_PREFIX}{prefix}"))
}

/// True for exactly `b3:` and 32 lowercase hex digits.
pub fn is_content_version(value: &str) -> bool {
    value
        .strip_prefix(CONTENT_VERSION_PREFIX)
        .is_some_and(|d| d.len() == DIGITS && hex(d))
}

/// The content version a derivative version names: exactly
/// `d<pipeline>-<32 lowercase hex>`, as a comic page folder (`d3-…`) or an
/// EPUB `publication.version` (`d1-…`). The pipeline must be decimal digits
/// and is not part of the binding. Metadata generations never qualify.
pub fn derivative_content_version(version: &str) -> Option<String> {
    let (pipeline, digest) = version.strip_prefix('d')?.split_once('-')?;
    if pipeline.is_empty() || !pipeline.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    (digest.len() == DIGITS).then_some(())?;
    content_version(digest)
}

/// The content version a comic derivative URL names through its folder,
/// `pages/<id>/d<pipeline>-<32 hex>/<file>`, as in a catalog cover or a
/// page `src`. Any query (such as `?v=`) is ignored.
pub fn comic_content_version(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let mut segments = path.trim_start_matches('/').split('/');
    if segments.next()? != "pages" {
        return None;
    }
    let _id = segments.next()?;
    let version = segments.next()?;
    segments.next()?;
    derivative_content_version(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    const D: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn comic_urls_name_their_source_digest_not_the_pipeline() {
        let want = Some(format!("b3:{D}"));
        assert_eq!(
            comic_content_version(&format!("pages/x/d3-{D}/0001.jpg?v=1")),
            want
        );
        assert_eq!(
            comic_content_version(&format!("/pages/x/d4-{D}/0002.jpg")),
            want
        );
        for bad in [
            format!("pages/x/v3-{D}/0001.jpg"),
            format!("pages/x/d-{D}/0001.jpg"),
            format!("pages/x/d3-{}/0001.jpg", &D[..31]),
            format!("pages/x/d3-{}0/0001.jpg", D),
            format!("pages/x/d3-{}/0001.jpg", D.to_uppercase()),
            format!("pages/x/d3-{D}"),
            format!("covers/x/d3-{D}/0001.jpg"),
            "pages/x/v3-10-20/0001.jpg?v=3-10-20".to_string(),
        ] {
            assert_eq!(comic_content_version(&bad), None, "{bad}");
        }
    }

    #[test]
    fn publication_versions_use_the_same_form() {
        assert_eq!(
            derivative_content_version(&format!("d1-{D}")),
            Some(format!("b3:{D}"))
        );
        for bad in [
            format!("dx-{D}"),
            format!("d1{D}"),
            format!("d1-{D}0"),
            format!("epub-v3-d1-{D}"),
            "epub-v3-v2-10-20".to_string(),
            format!("d-1-{}", &D[..30]),
        ] {
            assert_eq!(derivative_content_version(&bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_exact_form_is_a_content_version() {
        assert!(is_content_version(&format!("b3:{D}")));
        assert!(!is_content_version(&format!("b3:{}", &D[..31])));
        assert!(!is_content_version(&format!("B3:{D}")));
        assert!(!is_content_version(&format!("b3:{}", D.to_uppercase())));
        assert_eq!(
            content_version(&format!("{D}ffff")),
            Some(format!("b3:{D}"))
        );
        assert_eq!(content_version(&D[..31]), None);
    }

    #[test]
    fn a_bound_record_flattens_and_an_unbound_one_reads_back() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Place {
            book_id: String,
            page: u32,
        }
        let bound = BoundRecord {
            place: Place {
                book_id: "a".into(),
                page: 2,
            },
            content_version: Some(format!("b3:{D}")),
        };
        let json = serde_json::to_string(&bound).unwrap();
        assert!(json.contains("\"bookId\":\"a\"") && json.contains("\"contentVersion\""));
        let old = r#"{"bookId":"a","page":2}"#;
        let read: BoundRecord<Place> = serde_json::from_str(old).unwrap();
        assert_eq!(read.content_version, None);
        assert_eq!(read.place, bound.place);
    }
}
