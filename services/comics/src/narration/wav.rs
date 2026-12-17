use anyhow::{anyhow, Result};

pub const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_DURATION_MS: u64 = 120_000;
pub const MAX_WINDOW_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_WINDOW_DURATION_MS: u64 = 10 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavMetadata {
    pub bytes: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
}

pub fn validate_pcm16_mono(bytes: &[u8], expected_sample_rate: u32) -> Result<WavMetadata> {
    validate_pcm16_mono_bounded(
        bytes,
        expected_sample_rate,
        MAX_AUDIO_BYTES,
        MAX_DURATION_MS,
    )
}

fn validate_pcm16_mono_bounded(
    bytes: &[u8],
    expected_sample_rate: u32,
    max_bytes: usize,
    max_duration_ms: u64,
) -> Result<WavMetadata> {
    if bytes.len() > max_bytes
        || bytes.len() < 44
        || &bytes[0..4] != b"RIFF"
        || &bytes[8..12] != b"WAVE"
    {
        return Err(anyhow!("invalid or oversized WAV container"));
    }
    let mut offset = 12_usize;
    let mut format = None;
    let mut data_bytes = None;
    while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .ok_or_else(|| anyhow!("invalid WAV chunk size"))?;
        if end > bytes.len() {
            return Err(anyhow!("truncated WAV chunk"));
        }
        if id == b"fmt " {
            if size < 16 {
                return Err(anyhow!("invalid WAV format chunk"));
            }
            format = Some((
                u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap()),
                u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap()),
                u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap()),
                u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap()),
            ));
        } else if id == b"data" {
            data_bytes = Some(size as u64);
        }
        offset = end + (size % 2);
    }
    let (audio_format, channels, sample_rate, bits_per_sample) =
        format.ok_or_else(|| anyhow!("WAV format chunk is missing"))?;
    let data_bytes = data_bytes.ok_or_else(|| anyhow!("WAV data chunk is missing"))?;
    if audio_format != 1
        || channels != 1
        || bits_per_sample != 16
        || sample_rate != expected_sample_rate
    {
        return Err(anyhow!(
            "WAV must be mono PCM-16 at {expected_sample_rate} Hz"
        ));
    }
    let samples = data_bytes / 2;
    let duration_ms = samples.saturating_mul(1000) / sample_rate as u64;
    if duration_ms == 0 || duration_ms > max_duration_ms {
        return Err(anyhow!("WAV duration is outside narration limits"));
    }
    Ok(WavMetadata {
        bytes: bytes.len() as u64,
        duration_ms,
        sample_rate,
    })
}

pub fn validate_pcm16_mono_window(bytes: &[u8], expected_sample_rate: u32) -> Result<WavMetadata> {
    validate_pcm16_mono_bounded(
        bytes,
        expected_sample_rate,
        MAX_WINDOW_BYTES,
        MAX_WINDOW_DURATION_MS,
    )
}

pub fn pcm16_mono_data(bytes: &[u8], expected_sample_rate: u32) -> Result<&[u8]> {
    validate_pcm16_mono(bytes, expected_sample_rate)?;
    pcm_data(bytes)
}

pub fn silence_pcm16_mono(sample_rate: u32, pause_ms: u32) -> Result<Vec<u8>> {
    if pause_ms > 1_000 {
        return Err(anyhow!("narration stream pause is outside limits"));
    }
    Ok(vec![0; sample_rate as usize * pause_ms as usize / 1000 * 2])
}

pub fn concatenate_pcm16_mono(
    clips: &[Vec<u8>],
    expected_sample_rate: u32,
    pause_ms: u32,
) -> Result<(Vec<u8>, Vec<u32>)> {
    if clips.is_empty() {
        return Err(anyhow!("narration window requires at least one clip"));
    }
    if pause_ms > 1_000 {
        return Err(anyhow!("narration window pause is outside limits"));
    }
    let mut pcm = Vec::new();
    let mut starts_ms = Vec::with_capacity(clips.len());
    for (index, clip) in clips.iter().enumerate() {
        if index > 0 && pause_ms > 0 {
            pcm.resize(
                pcm.len() + expected_sample_rate as usize * pause_ms as usize / 1000 * 2,
                0,
            );
        }
        validate_pcm16_mono(clip, expected_sample_rate)?;
        let data = pcm_data(clip)?;
        starts_ms.push(((pcm.len() as u64 / 2) * 1000 / expected_sample_rate as u64) as u32);
        pcm.extend_from_slice(data);
    }
    let data_size =
        u32::try_from(pcm.len()).map_err(|_| anyhow!("narration window is too large"))?;
    let mut output = Vec::with_capacity(44 + pcm.len());
    output.extend_from_slice(b"RIFF");
    output.extend_from_slice(&(36_u32.saturating_add(data_size)).to_le_bytes());
    output.extend_from_slice(b"WAVEfmt ");
    output.extend_from_slice(&16_u32.to_le_bytes());
    output.extend_from_slice(&1_u16.to_le_bytes());
    output.extend_from_slice(&1_u16.to_le_bytes());
    output.extend_from_slice(&expected_sample_rate.to_le_bytes());
    output.extend_from_slice(&(expected_sample_rate * 2).to_le_bytes());
    output.extend_from_slice(&2_u16.to_le_bytes());
    output.extend_from_slice(&16_u16.to_le_bytes());
    output.extend_from_slice(b"data");
    output.extend_from_slice(&data_size.to_le_bytes());
    output.extend_from_slice(&pcm);
    validate_pcm16_mono_window(&output, expected_sample_rate)?;
    Ok((output, starts_ms))
}

fn pcm_data(bytes: &[u8]) -> Result<&[u8]> {
    let mut offset = 12_usize;
    while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .ok_or_else(|| anyhow!("invalid WAV chunk size"))?;
        if end > bytes.len() {
            return Err(anyhow!("truncated WAV chunk"));
        }
        if &bytes[offset..offset + 4] == b"data" {
            return Ok(&bytes[start..end]);
        }
        offset = end + (size % 2);
    }
    Err(anyhow!("WAV data chunk is missing"))
}

#[cfg(test)]
pub fn silent_wav(sample_rate: u32, samples: u32) -> Vec<u8> {
    let data_size = samples * 2;
    let mut bytes = Vec::with_capacity(44 + data_size as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    bytes.resize(44 + data_size as usize, 0);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_bounded_pcm16_mono() {
        let valid = silent_wav(24_000, 24_000);
        assert_eq!(
            validate_pcm16_mono(&valid, 24_000).unwrap().duration_ms,
            1000
        );
        assert!(validate_pcm16_mono(&valid, 22_050).is_err());
        assert!(validate_pcm16_mono(&valid[..40], 24_000).is_err());
    }

    #[test]
    fn concatenates_clips_with_exact_sentence_cues() {
        let first = silent_wav(24_000, 24_000);
        let second = silent_wav(24_000, 12_000);
        let (window, starts) = concatenate_pcm16_mono(&[first, second], 24_000, 250).unwrap();
        assert_eq!(starts, vec![0, 1250]);
        assert_eq!(
            validate_pcm16_mono_bounded(&window, 24_000, MAX_WINDOW_BYTES, MAX_WINDOW_DURATION_MS)
                .unwrap()
                .duration_ms,
            1750
        );
    }
}
