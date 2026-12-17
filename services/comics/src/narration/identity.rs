use super::extract::{SentenceSegment, EXTRACTION_VERSION, NORMALIZATION_VERSION};
use serde::{Deserialize, Serialize};

pub const IDENTITY_VERSION: &str = "kokoro-segment-v1";
pub const WORKER_PROTOCOL_VERSION: &str = "kokoro-worker-v1";
pub const STREAM_PROTOCOL_VERSION: &str = "narration-mp3-stream-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineDescriptor {
    pub model_revision: String,
    pub model_digest: String,
    pub voice: String,
    pub voice_digest: String,
    pub language_code: String,
    pub sample_rate: u32,
    pub format: String,
}

impl EngineDescriptor {
    pub fn voice(
        model_revision: impl Into<String>,
        model_digest: impl Into<String>,
        voice: impl Into<String>,
        voice_digest: impl Into<String>,
    ) -> Self {
        Self {
            model_revision: model_revision.into(),
            model_digest: model_digest.into(),
            voice: voice.into(),
            voice_digest: voice_digest.into(),
            language_code: "a".into(),
            sample_rate: 24_000,
            format: "wav-pcm16-mono".into(),
        }
    }

    pub fn bella(
        model_revision: impl Into<String>,
        model_digest: impl Into<String>,
        voice_digest: impl Into<String>,
    ) -> Self {
        Self::voice(model_revision, model_digest, "af_bella", voice_digest)
    }
}

pub fn segment_id(
    book_id: &str,
    generation: &str,
    segment: &SentenceSegment,
    engine: &EngineDescriptor,
) -> String {
    let mut hasher = blake3::Hasher::new();
    for value in [
        IDENTITY_VERSION,
        book_id,
        generation,
        &segment.resource,
        &segment.selector,
        EXTRACTION_VERSION,
        NORMALIZATION_VERSION,
        &segment.text_digest,
        &engine.model_revision,
        &engine.model_digest,
        &engine.voice,
        &engine.voice_digest,
        &engine.language_code,
        &engine.format,
        WORKER_PROTOCOL_VERSION,
    ] {
        update(&mut hasher, value.as_bytes());
    }
    hasher.update(&segment.start_offset.to_le_bytes());
    hasher.update(&segment.end_offset.to_le_bytes());
    hasher.update(&engine.sample_rate.to_le_bytes());
    hasher.update(&1_f32.to_bits().to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

fn update(hasher: &mut blake3::Hasher, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentence() -> SentenceSegment {
        SentenceSegment {
            ordinal: 0,
            resource: "chapter.xhtml".into(),
            selector: "#p1".into(),
            start_offset: 0,
            end_offset: 12,
            text: "Hello world.".into(),
            text_digest: blake3::hash(b"Hello world.").to_hex().to_string(),
        }
    }

    #[test]
    fn identity_is_stable_and_all_synthesis_inputs_matter() {
        let engine = EngineDescriptor::bella("revision", "model", "voice");
        let id = segment_id("book", "generation", &sentence(), &engine);
        assert_eq!(id, segment_id("book", "generation", &sentence(), &engine));
        let changed = EngineDescriptor::bella("revision-2", "model", "voice");
        assert_ne!(id, segment_id("book", "generation", &sentence(), &changed));
        let heart = EngineDescriptor::voice("revision", "model", "af_heart", "heart");
        assert_ne!(id, segment_id("book", "generation", &sentence(), &heart));
        let mut changed_sentence = sentence();
        changed_sentence.end_offset += 1;
        assert_ne!(
            id,
            segment_id("book", "generation", &changed_sentence, &engine)
        );
    }
}
