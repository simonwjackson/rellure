//! Content versions in replicated places, through the typed binding in
//! comics-rpc (`BoundRecord`, `contentVersion`: `b3:<32 lowercase hex>` of
//! the original bytes).
//!
//! A place written for a local title carries its content version. It
//! applies to a title only when the versions match; an unbound place
//! (written before binding, or by a node that does not bind) needs positive
//! evidence for its author instead. Older nodes ignore the field.
use comics_rpc::{is_content_version, BoundRecord};
use serde_json::{Map, Value};

/// The content version of a title whose full blake3 digest is `digest`.
pub fn from_digest(digest: &str) -> Option<String> {
    comics_rpc::content_version(digest)
}

/// What a place says about its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// No `contentVersion`: written before binding.
    Unbound,
    Bound(String),
    /// A `contentVersion` that is not `b3:<32 hex>`. It never matches.
    Malformed,
}

pub fn of_place(value: &[u8]) -> Binding {
    let Ok(place) = serde_json::from_slice::<Map<String, Value>>(value) else {
        return Binding::Malformed;
    };
    match place.get("contentVersion") {
        None => Binding::Unbound,
        Some(Value::String(v)) if is_content_version(v) => Binding::Bound(v.clone()),
        Some(_) => Binding::Malformed,
    }
}

/// Bind an encoded place to a content version.
pub fn bind<T: serde::Serialize>(place: T, version: Option<&str>) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&BoundRecord {
        place,
        content_version: version.map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_round_trip_their_binding() {
        let digest = "0123456789abcdef".repeat(4);
        let version = from_digest(&digest).unwrap();
        let place = serde_json::json!({"bookId":"x","page":1});
        let bound = bind(&place, Some(&version)).unwrap();
        assert_eq!(of_place(&bound), Binding::Bound(version));
        assert_eq!(of_place(&bind(&place, None).unwrap()), Binding::Unbound);
        assert_eq!(of_place(br#"{"contentVersion":7}"#), Binding::Malformed);
        assert_eq!(
            of_place(br#"{"contentVersion":"b3:XYZ"}"#),
            Binding::Malformed
        );
    }
}
