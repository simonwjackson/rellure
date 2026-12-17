//! Narration for the preview: each chapter's first two sentences as real
//! WAV audio (silence), so a fixture plays through the same player as the
//! live reader.
use reader_library::{Block, NarratedSentence, Narration};
use std::sync::Arc;

/// The content version every preview book's samples are for, shaped as a
/// derivative version. The preview never revises a book.
pub const VERSION: &str = "d1-00000000000000000000000000000001";

/// How long each sample sentence lasts.
const SENTENCE_MS: u32 = 4_000;

/// A PCM16 mono 24 kHz WAV of `ms` milliseconds of silence.
pub fn silence(ms: u32) -> Arc<[u8]> {
    let data = ms * 24 * 2;
    let mut wav = Vec::with_capacity(44 + data as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + data).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(24_000u32.to_le_bytes());
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data.to_le_bytes());
    wav.resize(44 + data as usize, 0);
    wav.into()
}

/// The first two sentences of a chapter's text, as the server would cut
/// them: at a full stop, question or exclamation mark and a space.
fn sentences(blocks: &[Block]) -> Vec<String> {
    let mut found = Vec::new();
    for block in blocks {
        let mut rest = block.text.trim();
        while !rest.is_empty() && found.len() < 2 {
            let end = rest
                .match_indices(['.', '?', '!'])
                .map(|(i, _)| i + 1)
                .find(|&i| rest[i..].is_empty() || rest[i..].starts_with(char::is_whitespace))
                .unwrap_or(rest.len());
            found.push(rest[..end].to_string());
            rest = rest[end..].trim_start();
        }
    }
    found
}

/// The sample of chapter `key` of book `id`, or None for a chapter with no text.
pub fn sample(id: &str, key: &str, blocks: &[Block]) -> Option<Narration> {
    let sentences: Vec<NarratedSentence> = sentences(blocks)
        .into_iter()
        .zip(0..)
        .map(|(text, n)| NarratedSentence {
            text,
            start_ms: n * SENTENCE_MS,
            duration_ms: SENTENCE_MS,
        })
        .collect();
    let count = sentences.len() as u32;
    (count > 0).then(|| Narration {
        book: id.into(),
        version: VERSION.into(),
        start: reader_library::NarrationStart::Chapter,
        chapter: key.into(),
        audio: silence(count * SENTENCE_MS),
        duration_ms: count * SENTENCE_MS,
        sentences,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_library::BlockKind;

    fn block(text: &str) -> Block {
        Block {
            text: text.into(),
            kind: BlockKind::Paragraph,
            blank_lines_before: 0,
            blank_lines_after: 0,
            emphasis: vec![],
            language: None,
        }
    }

    #[test]
    fn a_sample_holds_the_first_two_sentences_across_blocks() {
        let blocks = [block("One"), block("Two is 3.5 long. Three! Four.")];
        let n = sample("k", "c1", &blocks).unwrap();
        let text: Vec<_> = n.sentences.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, ["One", "Two is 3.5 long."]);
        assert_eq!(n.duration_ms, 2 * SENTENCE_MS);
        assert_eq!(n.audio.len(), 44 + 2 * SENTENCE_MS as usize * 48);
        assert_eq!(n.version, VERSION);
        assert!(sample("k", "c1", &[]).is_none());
    }
}
