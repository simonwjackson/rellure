//! Adding a file to a library over the member-only `Upload` node channel.
//!
//! The asker sends a u32-length JSON [`UploadRequest`], then exactly
//! `size` raw bytes, then finishes its side of the stream. The library
//! answers one u32-length JSON [`UploadOutcome`]. A stream that ends before
//! `size` bytes gets no answer and leaves nothing behind.
use serde::{Deserialize, Serialize};

/// The largest file a library accepts, the same as the mirror's per-item cap.
pub const MAX_UPLOAD: u64 = 4 << 30;
/// The largest request header a library reads.
pub const MAX_UPLOAD_HEADER: u32 = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct UploadRequest {
    /// The file's own name, used for the stored file. Never a path.
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UploadOutcome {
    /// Stored under this file name. The library lists it after its next scan.
    Added {
        name: String,
    },
    Skipped {
        reason: UploadSkip,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UploadSkip {
    /// Not a CBZ, CBR, PDF or EPUB, judged by its contents.
    Unsupported,
    /// The library already holds a file with the same bytes.
    Duplicate,
    /// An EPUB with DRM.
    Drm,
    /// Looks like a supported format but cannot be read.
    Damaged,
    /// Larger than [`MAX_UPLOAD`].
    TooLarge,
    /// Storing it would leave less than the library's disk reserve.
    NoSpace,
    /// The library does not take changes, or failed to store the file.
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_have_stable_wire_names() {
        let added = UploadOutcome::Added {
            name: "Kelp Street 7.cbz".into(),
        };
        assert_eq!(
            serde_json::to_string(&added).unwrap(),
            r#"{"kind":"added","name":"Kelp Street 7.cbz"}"#
        );
        let skipped = UploadOutcome::Skipped {
            reason: UploadSkip::NoSpace,
        };
        assert_eq!(
            serde_json::to_string(&skipped).unwrap(),
            r#"{"kind":"skipped","reason":"noSpace"}"#
        );
    }
}
