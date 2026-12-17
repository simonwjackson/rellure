use super::extract::{SentenceIndex, EXTRACTION_VERSION};
use super::identity::{EngineDescriptor, STREAM_PROTOCOL_VERSION};
use super::wav::{
    concatenate_pcm16_mono, validate_pcm16_mono, validate_pcm16_mono_window, WavMetadata,
    MAX_WINDOW_BYTES,
};
use crate::epub::publication::{safe_identifier, PublicationManifest};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const NARRATION_ROUTE: &str = "/narration";
pub const NARRATION_WILDCARD_ROUTE: &str = "/narration/*path";
const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_NARRATION_CACHE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const ACCESS_TOUCH_INTERVAL: Duration = Duration::from_secs(60);
const RECENT_CLIP_LEASE: Duration = Duration::from_secs(5 * 60);
static INDEX_BUILD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static CLIP_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static WINDOW_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static ACCESS_TOUCHES: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipManifest {
    pub book_id: String,
    pub generation: String,
    pub segment_id: String,
    pub engine: EngineDescriptor,
    pub media_type: String,
    pub bytes: u64,
    pub digest: String,
    pub duration_ms: u64,
    pub sample_rate: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowManifest {
    pub book_id: String,
    pub generation: String,
    pub window_id: String,
    pub segment_ids: Vec<String>,
    pub starts_ms: Vec<u32>,
    pub durations_ms: Vec<u32>,
    pub media_type: String,
    pub bytes: u64,
    pub digest: String,
    pub duration_ms: u64,
    pub sample_rate: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidationMarker {
    digest: String,
    bytes: u64,
    modified_unix_nanos: u128,
}

pub fn load_or_build_index(
    cache_root: &Path,
    manifest: &PublicationManifest,
    publication_root: &Path,
    max_cache_bytes: u64,
) -> Result<SentenceIndex> {
    let _guard = INDEX_BUILD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| anyhow!("narration index lock is poisoned"))?;
    let path = index_path(cache_root, &manifest.book_id, &manifest.generation);
    remove_stale_indexes(cache_root, &manifest.book_id, &manifest.generation)?;
    if let Ok(metadata) = std::fs::metadata(&path) {
        if metadata.len() <= MAX_INDEX_BYTES {
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(index) = serde_json::from_slice::<SentenceIndex>(&bytes) {
                    if index.validate(manifest).is_ok() {
                        return Ok(index);
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    let index = SentenceIndex::build(manifest, publication_root)?;
    let mut bytes = serde_json::to_vec_pretty(&index)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        return Err(anyhow!("narration sentence index exceeds its size limit"));
    }
    ensure_cache_capacity(cache_root, bytes.len() as u64, max_cache_bytes, None)?;
    write_bytes_durably(&path, &bytes)?;
    Ok(index)
}

fn remove_stale_indexes(cache_root: &Path, book_id: &str, generation: &str) -> Result<()> {
    let root = cache_root.join("narration").join(book_id).join(generation);
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("epub-sentences-") && name != EXTRACTION_VERSION {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub fn index_path(cache_root: &Path, book_id: &str, generation: &str) -> PathBuf {
    cache_root
        .join("narration")
        .join(book_id)
        .join(generation)
        .join(EXTRACTION_VERSION)
        .join("index.json")
}

pub fn clip_root(cache_root: &Path, book_id: &str, generation: &str, segment_id: &str) -> PathBuf {
    cache_root
        .join("narration")
        .join(book_id)
        .join(generation)
        .join("clips")
        .join(segment_id)
}

pub fn clip_url(book_id: &str, generation: &str, segment_id: &str) -> String {
    format!("{NARRATION_ROUTE}/{book_id}/{generation}/{segment_id}/audio.wav")
}

pub fn window_url(book_id: &str, generation: &str, window_id: &str) -> String {
    format!("{NARRATION_ROUTE}/{book_id}/{generation}/windows/{window_id}/audio.wav")
}

pub fn stream_id(
    book_id: &str,
    generation: &str,
    index_digest: &str,
    start_ordinal: u32,
    pause_ms: u32,
    engine: &EngineDescriptor,
) -> String {
    let mut identity = blake3::Hasher::new();
    identity.update(STREAM_PROTOCOL_VERSION.as_bytes());
    identity.update(&[0]);
    for value in [book_id, generation, index_digest] {
        identity.update(value.as_bytes());
        identity.update(&[0]);
    }
    identity.update(&start_ordinal.to_le_bytes());
    identity.update(&pause_ms.to_le_bytes());
    for value in [
        EXTRACTION_VERSION,
        engine.model_revision.as_str(),
        engine.model_digest.as_str(),
        engine.voice.as_str(),
        engine.voice_digest.as_str(),
        engine.format.as_str(),
    ] {
        identity.update(value.as_bytes());
        identity.update(&[0]);
    }
    identity.update(&engine.sample_rate.to_le_bytes());
    identity.finalize().to_hex().to_string()
}

pub fn stream_url(
    book_id: &str,
    generation: &str,
    voice: &str,
    start_ordinal: u32,
    pause_ms: u32,
    stream_id: &str,
) -> String {
    format!(
        "{NARRATION_ROUTE}/{book_id}/{generation}/streams/{voice}/{start_ordinal}/{pause_ms}/{stream_id}/audio.mp3"
    )
}

fn window_root(cache_root: &Path, book_id: &str, generation: &str, window_id: &str) -> PathBuf {
    cache_root
        .join("narration")
        .join(book_id)
        .join(generation)
        .join("windows")
        .join(window_id)
}

pub fn load_or_build_window(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_ids: &[String],
    pause_ms: u32,
    max_cache_bytes: u64,
) -> Result<(WindowManifest, PathBuf)> {
    if !safe_identifier(book_id) || !safe_identifier(generation) {
        return Err(anyhow!("invalid narration window identity"));
    }
    let _guard = WINDOW_CACHE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| anyhow!("narration window lock is poisoned"))?;
    if segment_ids.is_empty() || segment_ids.len() > 64 {
        return Err(anyhow!("narration window segment count is invalid"));
    }
    let mut identity = blake3::Hasher::new();
    identity.update(b"narration-window-v1\0");
    identity.update(book_id.as_bytes());
    identity.update(&[0]);
    identity.update(generation.as_bytes());
    identity.update(&pause_ms.to_le_bytes());
    for id in segment_ids {
        identity.update(&[0]);
        identity.update(id.as_bytes());
    }
    let window_id = identity.finalize().to_hex().to_string();
    let root = window_root(cache_root, book_id, generation, &window_id);
    if let Ok(loaded) = load_window(cache_root, book_id, generation, &window_id) {
        return Ok(loaded);
    }
    let mut clips = Vec::with_capacity(segment_ids.len());
    let mut durations_ms = Vec::with_capacity(segment_ids.len());
    let mut sample_rate = None;
    for id in segment_ids {
        let (manifest, path) = load_clip(cache_root, book_id, generation, id)?;
        sample_rate.get_or_insert(manifest.sample_rate);
        if sample_rate != Some(manifest.sample_rate) {
            return Err(anyhow!("narration window clips use different sample rates"));
        }
        durations_ms.push(manifest.duration_ms.try_into().unwrap_or(u32::MAX));
        clips.push(std::fs::read(path)?);
    }
    let sample_rate = sample_rate.ok_or_else(|| anyhow!("narration window has no sample rate"))?;
    let (audio, starts_ms) = concatenate_pcm16_mono(&clips, sample_rate, pause_ms)?;
    if audio.len() > MAX_WINDOW_BYTES {
        return Err(anyhow!("narration window exceeds its size limit"));
    }
    ensure_cache_capacity(cache_root, audio.len() as u64, max_cache_bytes, None)?;
    let manifest = WindowManifest {
        book_id: book_id.into(),
        generation: generation.into(),
        window_id: window_id.clone(),
        segment_ids: segment_ids.to_vec(),
        starts_ms,
        durations_ms,
        media_type: "audio/wav".into(),
        bytes: audio.len() as u64,
        digest: blake3::hash(&audio).to_hex().to_string(),
        duration_ms: validate_window(&audio, sample_rate)?.duration_ms,
        sample_rate,
    };
    let staging = cache_root
        .join("staging/narration")
        .join(format!("window-{window_id}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    write_file_durably(&staging.join("audio.wav"), &audio)?;
    write_json_durably(&staging.join("manifest.json"), &manifest)?;
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    std::fs::rename(&staging, &root)?;
    write_access_marker(&root, None);
    Ok((manifest, root.join("audio.wav")))
}

pub fn load_window(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    window_id: &str,
) -> Result<(WindowManifest, PathBuf)> {
    if !safe_identifier(book_id) || !safe_identifier(generation) || !safe_identifier(window_id) {
        return Err(anyhow!("invalid narration window identity"));
    }
    let root = window_root(cache_root, book_id, generation, window_id);
    let manifest: WindowManifest =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json"))?)?;
    if manifest.book_id != book_id
        || manifest.generation != generation
        || manifest.window_id != window_id
        || manifest.media_type != "audio/wav"
        || manifest.segment_ids.is_empty()
        || manifest.segment_ids.len() != manifest.starts_ms.len()
        || manifest.segment_ids.len() != manifest.durations_ms.len()
        || manifest.starts_ms.first() != Some(&0)
        || manifest.starts_ms.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(anyhow!("narration window manifest identity is invalid"));
    }
    let audio = root.join("audio.wav");
    let bytes = std::fs::read(&audio)?;
    if bytes.len() as u64 != manifest.bytes
        || blake3::hash(&bytes).to_hex().as_str() != manifest.digest
    {
        return Err(anyhow!("narration window bytes are invalid"));
    }
    let metadata = validate_window(&bytes, manifest.sample_rate)?;
    if metadata.duration_ms != manifest.duration_ms
        || manifest
            .starts_ms
            .iter()
            .zip(&manifest.durations_ms)
            .any(|(start, duration)| {
                u64::from(*start).saturating_add(u64::from(*duration)) > manifest.duration_ms
            })
    {
        return Err(anyhow!("narration window cue manifest is invalid"));
    }
    touch_clip_access(&root);
    Ok((manifest, audio))
}

fn validate_window(bytes: &[u8], sample_rate: u32) -> Result<WavMetadata> {
    validate_pcm16_mono_window(bytes, sample_rate)
}

pub fn load_clip(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_id: &str,
) -> Result<(ClipManifest, PathBuf)> {
    let _guard = CLIP_CACHE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| anyhow!("narration cache lock is poisoned"))?;
    load_clip_unlocked(cache_root, book_id, generation, segment_id, true)
}

fn load_clip_unlocked(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_id: &str,
    touch: bool,
) -> Result<(ClipManifest, PathBuf)> {
    if !safe_identifier(book_id) || !safe_identifier(generation) || !safe_identifier(segment_id) {
        return Err(anyhow!("invalid narration clip identity"));
    }
    let root = clip_root(cache_root, book_id, generation, segment_id);
    let manifest_path = root.join("manifest.json");
    if std::fs::metadata(&manifest_path)?.len() > 64 * 1024 {
        return Err(anyhow!("narration clip manifest exceeds its size limit"));
    }
    let manifest: ClipManifest = serde_json::from_slice(&std::fs::read(manifest_path)?)?;
    if manifest.book_id != book_id
        || manifest.generation != generation
        || manifest.segment_id != segment_id
        || manifest.media_type != "audio/wav"
    {
        return Err(anyhow!("narration clip manifest identity is invalid"));
    }
    let audio = root.join("audio.wav");
    if std::fs::metadata(&audio)?.len() != manifest.bytes {
        return Err(anyhow!("narration clip size is invalid"));
    }
    let audio_metadata = std::fs::metadata(&audio)?;
    let marker: ValidationMarker =
        serde_json::from_slice(&std::fs::read(root.join("validated.json"))?)?;
    let modified_unix_nanos = audio_metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    if marker.digest != manifest.digest
        || marker.bytes != manifest.bytes
        || marker.modified_unix_nanos != modified_unix_nanos
    {
        return Err(anyhow!("narration clip validation marker is invalid"));
    }
    if touch {
        touch_clip_access(&root);
    }
    Ok((manifest, audio))
}

pub fn finalize_clip(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_id: &str,
    engine: &EngineDescriptor,
    staged_audio: &Path,
    max_cache_bytes: u64,
) -> Result<ClipManifest> {
    let _guard = CLIP_CACHE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| anyhow!("narration cache lock is poisoned"))?;
    if let Ok((manifest, _)) = load_clip_unlocked(cache_root, book_id, generation, segment_id, true)
    {
        return Ok(manifest);
    }
    if !safe_identifier(book_id) || !safe_identifier(generation) || !safe_identifier(segment_id) {
        return Err(anyhow!("invalid narration clip identity"));
    }
    let bytes = std::fs::read(staged_audio).context("read staged narration audio")?;
    let metadata = validate_pcm16_mono(&bytes, engine.sample_rate)?;
    let destination = clip_root(cache_root, book_id, generation, segment_id);
    if destination.exists() {
        // Exclude corrupt/incomplete bytes for this same immutable key before
        // selecting unrelated LRU clips for eviction.
        std::fs::remove_dir_all(&destination)?;
    }
    ensure_cache_capacity(
        cache_root,
        metadata.bytes.saturating_add(64 * 1024),
        max_cache_bytes,
        Some(&destination),
    )?;
    let manifest = ClipManifest {
        book_id: book_id.into(),
        generation: generation.into(),
        segment_id: segment_id.into(),
        engine: engine.clone(),
        media_type: "audio/wav".into(),
        bytes: metadata.bytes,
        digest: blake3::hash(&bytes).to_hex().to_string(),
        duration_ms: metadata.duration_ms,
        sample_rate: metadata.sample_rate,
    };
    let staging = cache_root
        .join("staging/narration")
        .join(format!("{segment_id}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let staged_destination = staging.join("audio.wav");
    write_file_durably(&staged_destination, &bytes)?;
    write_json_durably(&staging.join("manifest.json"), &manifest)?;
    let modified_unix_nanos = std::fs::metadata(&staged_destination)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    write_json_durably(
        &staging.join("validated.json"),
        &ValidationMarker {
            digest: manifest.digest.clone(),
            bytes: manifest.bytes,
            modified_unix_nanos,
        },
    )?;

    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
        sync_directory(parent)?;
    }
    match std::fs::rename(&staging, &destination) {
        Ok(()) => {
            if let Some(parent) = destination.parent() {
                sync_directory(parent)?;
            }
            Ok(manifest)
        }
        Err(error) if destination.exists() => {
            let _ = std::fs::remove_dir_all(staging);
            load_clip_unlocked(cache_root, book_id, generation, segment_id, true)
                .map(|(existing, _)| existing)
                .map_err(|_| error.into())
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(staging);
            Err(error.into())
        }
    }
}

pub fn reconcile_narration_cache(cache_root: &Path) -> Result<()> {
    let root = cache_root.join("narration");
    if !root.exists() {
        return Ok(());
    }
    let manifests = walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file() && entry.file_name() == "manifest.json")
        .map(|entry| entry.path().to_path_buf())
        .collect::<Vec<_>>();
    for path in manifests {
        let clip = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ClipManifest>(&bytes).ok());
        let valid = clip.as_ref().is_some_and(|clip| {
            let guard = CLIP_CACHE_LOCK
                .get_or_init(|| Mutex::new(()))
                .lock()
                .expect("narration cache lock poisoned");
            let valid = validate_clip_unlocked(
                cache_root,
                &clip.book_id,
                &clip.generation,
                &clip.segment_id,
                false,
            )
            .is_ok();
            drop(guard);
            valid
        });
        if !valid {
            if let Some(parent) = path.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }
    Ok(())
}

pub fn validate_clip(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_id: &str,
) -> Result<ClipManifest> {
    let _guard = CLIP_CACHE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| anyhow!("narration cache lock is poisoned"))?;
    validate_clip_unlocked(cache_root, book_id, generation, segment_id, true)
}

fn validate_clip_unlocked(
    cache_root: &Path,
    book_id: &str,
    generation: &str,
    segment_id: &str,
    touch: bool,
) -> Result<ClipManifest> {
    let (manifest, audio) = load_clip_unlocked(cache_root, book_id, generation, segment_id, touch)?;
    let bytes = std::fs::read(audio)?;
    let metadata = validate_pcm16_mono(&bytes, manifest.engine.sample_rate)?;
    if metadata.bytes != manifest.bytes
        || metadata.duration_ms != manifest.duration_ms
        || metadata.sample_rate != manifest.sample_rate
        || blake3::hash(&bytes).to_hex().as_str() != manifest.digest
    {
        return Err(anyhow!("narration clip integrity check failed"));
    }
    Ok(manifest)
}

fn write_access_marker(root: &Path, modified: Option<SystemTime>) {
    let marker = root.join("accessed");
    let _ = std::fs::write(&marker, []);
    if let Some(modified) = modified {
        let _ = filetime::set_file_mtime(&marker, filetime::FileTime::from_system_time(modified));
    }
}

fn touch_clip_access(root: &Path) {
    let now = Instant::now();
    let mut touches = ACCESS_TOUCHES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("narration access lock poisoned");
    if touches
        .get(root)
        .is_some_and(|previous| now.duration_since(*previous) < ACCESS_TOUCH_INTERVAL)
    {
        return;
    }
    touches.insert(root.to_path_buf(), now);
    write_access_marker(root, None);
}

fn ensure_cache_capacity(
    cache_root: &Path,
    incoming: u64,
    max_cache_bytes: u64,
    preserve: Option<&Path>,
) -> Result<()> {
    if incoming > max_cache_bytes {
        return Err(anyhow!("narration artifact exceeds cache capacity"));
    }
    let narration_root = cache_root.join("narration");
    let mut used = narration_cache_bytes(&narration_root)?;
    if used.saturating_add(incoming) <= max_cache_bytes {
        return Ok(());
    }
    let lease_cutoff = SystemTime::now()
        .checked_sub(RECENT_CLIP_LEASE)
        .unwrap_or(UNIX_EPOCH);
    let mut clips = walkdir::WalkDir::new(&narration_root)
        .min_depth(1)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file() && entry.file_name() == "manifest.json")
        .filter_map(|entry| {
            let root = entry.path().parent()?.to_path_buf();
            if preserve.is_some_and(|path| path == root) || !root.join("audio.wav").is_file() {
                return None;
            }
            let access = std::fs::metadata(root.join("accessed"))
                .or_else(|_| std::fs::metadata(entry.path()))
                .and_then(|metadata| metadata.modified())
                .unwrap_or(UNIX_EPOCH);
            if access > lease_cutoff {
                return None;
            }
            let bytes = narration_cache_bytes(&root).ok()?;
            Some((access, root, bytes))
        })
        .collect::<Vec<_>>();
    clips.sort_by_key(|(access, _, _)| *access);
    for (_, root, bytes) in clips {
        std::fs::remove_dir_all(root)?;
        used = used.saturating_sub(bytes);
        if used.saturating_add(incoming) <= max_cache_bytes {
            return Ok(());
        }
    }
    Err(anyhow!("narration cache capacity is exhausted"))
}

fn narration_cache_bytes(root: &Path) -> Result<u64> {
    if !root.exists() {
        return Ok(0);
    }
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .try_fold(0_u64, |total, entry| {
            Ok(total.saturating_add(entry.metadata()?.len()))
        })
}

fn write_json_durably<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_bytes_durably(path, &bytes)
}

fn write_bytes_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_file_durably(&temporary, bytes)?;
    std::fs::rename(&temporary, path)?;
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

fn write_file_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

pub fn wav_metadata(bytes: &[u8], sample_rate: u32) -> Result<WavMetadata> {
    validate_pcm16_mono(bytes, sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::narration::wav::silent_wav;

    fn temporary() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "narration-cache-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    fn write_clip(root: &Path, segment: &str, samples: u32, capacity: u64) -> ClipManifest {
        let staged = root.join(format!("{segment}.wav"));
        std::fs::write(&staged, silent_wav(24_000, samples)).unwrap();
        finalize_clip(
            root,
            "book",
            "generation",
            segment,
            &EngineDescriptor::bella("revision", "model", "voice"),
            &staged,
            capacity,
        )
        .unwrap()
    }

    #[test]
    fn finalized_clips_are_validated_and_reused() {
        let root = temporary();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let clip = write_clip(&root, "segment", 24_000, DEFAULT_NARRATION_CACHE_BYTES);
        assert_eq!(clip.duration_ms, 1000);
        assert_eq!(
            validate_clip(&root, "book", "generation", "segment").unwrap(),
            clip
        );
        std::fs::write(
            clip_root(&root, "book", "generation", "segment").join("audio.wav"),
            b"bad",
        )
        .unwrap();
        assert!(load_clip(&root, "book", "generation", "segment").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn same_size_corruption_fails_full_validation() {
        let root = temporary();
        std::fs::create_dir_all(&root).unwrap();
        write_clip(&root, "segment", 100, DEFAULT_NARRATION_CACHE_BYTES);
        let audio = clip_root(&root, "book", "generation", "segment").join("audio.wav");
        let mut bytes = std::fs::read(&audio).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&audio, bytes).unwrap();
        assert!(load_clip(&root, "book", "generation", "segment").is_err());
        assert!(validate_clip(&root, "book", "generation", "segment").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn evicts_the_least_recently_opened_clip_before_finalizing() {
        let root = temporary().join("lru");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let first = write_clip(&root, "first", 100, DEFAULT_NARRATION_CACHE_BYTES);
        let second = write_clip(&root, "second", 100, DEFAULT_NARRATION_CACHE_BYTES);
        let old = SystemTime::now() - RECENT_CLIP_LEASE - Duration::from_secs(30);
        write_access_marker(&clip_root(&root, "book", "generation", "second"), Some(old));
        load_clip(&root, "book", "generation", "first").unwrap();
        let used = narration_cache_bytes(&root.join("narration")).unwrap();
        let capacity = used
            .saturating_add(first.bytes)
            .saturating_add(64 * 1024)
            .saturating_sub(1);
        write_clip(&root, "third", 100, capacity);
        assert!(clip_root(&root, "book", "generation", "first").exists());
        assert!(!clip_root(&root, "book", "generation", "second").exists());
        assert!(clip_root(&root, "book", "generation", "third").exists());
        assert!(second.bytes > 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
