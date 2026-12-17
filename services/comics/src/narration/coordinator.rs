use super::cache::{
    clip_root, finalize_clip, load_clip, validate_clip, DEFAULT_NARRATION_CACHE_BYTES,
};
use super::extract::SentenceSegment;
use super::identity::{segment_id, EngineDescriptor};
use super::wav::MAX_AUDIO_BYTES;
use crate::db::catalog::CatalogStore;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::warn;

const DEFAULT_QUEUE_CAPACITY: usize = 16;
const FAILURE_COOLDOWN: Duration = Duration::from_secs(15);
const MAX_SYNTHESIS_ATTEMPTS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueState {
    Ready,
    Queued,
    Deferred,
    Failed {
        message: String,
        retry_after_ms: u32,
    },
}

#[derive(Clone, Debug)]
pub struct NarrationJob {
    pub book_id: String,
    pub generation: String,
    pub segment: SentenceSegment,
    pub segment_id: String,
    pub engine: EngineDescriptor,
}

pub struct NarrationCoordinator {
    cache_root: PathBuf,
    engines: HashMap<String, EngineDescriptor>,
    sender: Option<mpsc::Sender<NarrationJob>>,
    states: Arc<Mutex<HashMap<String, InternalState>>>,
    max_cache_bytes: u64,
    ffmpeg: Option<PathBuf>,
}

#[derive(Clone, Debug)]
enum InternalState {
    Queued,
    Failed { message: String, retry_at: Instant },
}

impl NarrationCoordinator {
    pub fn disabled(cache_root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            cache_root,
            engines: HashMap::new(),
            sender: None,
            states: Arc::new(Mutex::new(HashMap::new())),
            max_cache_bytes: DEFAULT_NARRATION_CACHE_BYTES,
            ffmpeg: None,
        })
    }

    pub fn start(
        cache_root: PathBuf,
        command: PathBuf,
        engines: Vec<EngineDescriptor>,
        catalog: Arc<CatalogStore>,
        max_cache_bytes: u64,
        ffmpeg: PathBuf,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel(DEFAULT_QUEUE_CAPACITY);
        let states = Arc::new(Mutex::new(HashMap::new()));
        let engines: HashMap<_, _> = engines
            .into_iter()
            .map(|engine| (engine.voice.clone(), engine))
            .collect();
        let coordinator = Arc::new(Self {
            cache_root: cache_root.clone(),
            engines,
            sender: Some(sender),
            states: states.clone(),
            max_cache_bytes,
            ffmpeg: Some(ffmpeg),
        });
        thread::Builder::new()
            .name("narration-worker".into())
            .spawn(move || {
                run_worker(
                    receiver,
                    states,
                    cache_root,
                    command,
                    catalog,
                    max_cache_bytes,
                )
            })
            .expect("start narration worker coordinator");
        coordinator
    }

    pub fn enabled(&self) -> bool {
        self.sender.is_some()
    }

    pub fn engine(&self, voice: &str) -> Option<&EngineDescriptor> {
        self.engines.get(voice)
    }

    pub fn max_cache_bytes(&self) -> u64 {
        self.max_cache_bytes
    }

    pub fn ffmpeg(&self) -> Option<&Path> {
        self.ffmpeg.as_deref()
    }

    pub async fn wait_for_clip(
        &self,
        book_id: &str,
        generation: &str,
        segment: &SentenceSegment,
        voice: &str,
        timeout: Duration,
    ) -> Result<PathBuf> {
        let deadline = Instant::now() + timeout;
        loop {
            let (id, state) = self
                .prepare(book_id, generation, segment, voice)
                .ok_or_else(|| anyhow!("narration voice is unavailable"))?;
            match state {
                QueueState::Ready => {
                    let (_, path) = load_clip(&self.cache_root, book_id, generation, &id)?;
                    return Ok(path);
                }
                QueueState::Failed { message, .. } => return Err(anyhow!(message)),
                QueueState::Queued | QueueState::Deferred if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                QueueState::Queued | QueueState::Deferred => {
                    return Err(anyhow!("narration synthesis timed out"));
                }
            }
        }
    }

    pub fn prepare(
        &self,
        book_id: &str,
        generation: &str,
        segment: &SentenceSegment,
        voice: &str,
    ) -> Option<(String, QueueState)> {
        let engine = self.engines.get(voice)?;
        let id = segment_id(book_id, generation, segment, engine);
        if load_clip(&self.cache_root, book_id, generation, &id).is_ok() {
            return Some((id, QueueState::Ready));
        }
        let Some(sender) = &self.sender else {
            return Some((
                id,
                QueueState::Failed {
                    message: "narration synthesis is disabled".into(),
                    retry_after_ms: 0,
                },
            ));
        };
        let mut states = self.states.lock().expect("narration state lock poisoned");
        if let Some(state) = states.get(&id) {
            match state {
                InternalState::Queued => return Some((id, QueueState::Queued)),
                InternalState::Failed { message, retry_at } if *retry_at > Instant::now() => {
                    return Some((
                        id,
                        QueueState::Failed {
                            message: message.clone(),
                            retry_after_ms: retry_at
                                .saturating_duration_since(Instant::now())
                                .as_millis()
                                .min(u32::MAX as u128)
                                as u32,
                        },
                    ));
                }
                InternalState::Failed { .. } => {
                    states.remove(&id);
                }
            }
        }
        let job = NarrationJob {
            book_id: book_id.into(),
            generation: generation.into(),
            segment: segment.clone(),
            segment_id: id.clone(),
            engine: engine.clone(),
        };
        Some(match sender.try_send(job) {
            Ok(()) => {
                states.insert(id.clone(), InternalState::Queued);
                (id, QueueState::Queued)
            }
            Err(mpsc::error::TrySendError::Full(_)) => (id, QueueState::Deferred),
            Err(mpsc::error::TrySendError::Closed(_)) => (
                id,
                QueueState::Failed {
                    message: "narration worker is unavailable".into(),
                    retry_after_ms: 5_000,
                },
            ),
        })
    }
}

fn run_worker(
    mut receiver: mpsc::Receiver<NarrationJob>,
    states: Arc<Mutex<HashMap<String, InternalState>>>,
    cache_root: PathBuf,
    command: PathBuf,
    catalog: Arc<CatalogStore>,
    max_cache_bytes: u64,
) {
    let mut worker = None;
    while let Some(job) = receiver.blocking_recv() {
        let active = catalog
            .prose_publication(&job.book_id)
            .ok()
            .flatten()
            .is_some_and(|publication| publication.version == job.generation);
        let result = if active {
            synthesize_job(
                &cache_root,
                &command,
                &job.engine,
                &job,
                &catalog,
                &mut worker,
                max_cache_bytes,
            )
        } else {
            Ok(())
        };
        let mut state = states.lock().expect("narration state lock poisoned");
        match result {
            Ok(()) => {
                state.remove(&job.segment_id);
            }
            Err(error) => {
                warn!(segment = %job.segment_id, %error, "narration synthesis failed");
                state.retain(|_, entry| {
                    !matches!(entry, InternalState::Failed { retry_at, .. } if *retry_at <= Instant::now())
                });
                if state.len() < DEFAULT_QUEUE_CAPACITY * 4 {
                    state.insert(
                        job.segment_id,
                        InternalState::Failed {
                            message: error.to_string(),
                            retry_at: Instant::now() + FAILURE_COOLDOWN,
                        },
                    );
                }
            }
        }
    }
}

struct PersistentWorker {
    child: Child,
    stdin: ChildStdin,
    responses: std_mpsc::Receiver<Result<String, String>>,
}

impl PersistentWorker {
    fn start(command: &Path) -> Result<Self> {
        let stderr =
            std::fs::File::create(std::env::temp_dir().join("comics-narration-worker.log"))?;
        let mut child = Command::new(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .with_context(|| format!("start narration worker {}", command.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("narration worker stdin is unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("narration worker stdout is unavailable"))?;
        let (sender, responses) = std_mpsc::sync_channel(1);
        thread::Builder::new()
            .name("narration-worker-responses".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => {
                            let _ = sender.send(Err("narration worker closed its output".into()));
                            break;
                        }
                        Ok(_) => {
                            if sender.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error.to_string()));
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            child,
            stdin,
            responses,
        })
    }

    fn invoke(
        &mut self,
        request: &WorkerRequest,
        engine: &EngineDescriptor,
        output: &Path,
    ) -> Result<()> {
        serde_json::to_writer(&mut self.stdin, request)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        let line = match self.responses.recv_timeout(Duration::from_secs(120)) {
            Ok(line) => line.map_err(anyhow::Error::msg)?,
            Err(_) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Err(anyhow!("narration worker timed out"));
            }
        };
        if line.len() > 4 * 1024 * 1024 {
            return Err(anyhow!("narration worker output exceeds its size limit"));
        }
        let response: WorkerResponse =
            serde_json::from_str(&line).context("decode narration worker response")?;
        validate_worker_response(response, request, engine, output)
    }
}

impl Drop for PersistentWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn synthesize_job(
    cache_root: &Path,
    command: &Path,
    engine: &EngineDescriptor,
    job: &NarrationJob,
    catalog: &CatalogStore,
    worker: &mut Option<PersistentWorker>,
    max_cache_bytes: u64,
) -> Result<()> {
    if load_clip(cache_root, &job.book_id, &job.generation, &job.segment_id).is_ok() {
        if validate_clip(cache_root, &job.book_id, &job.generation, &job.segment_id).is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_dir_all(clip_root(
            cache_root,
            &job.book_id,
            &job.generation,
            &job.segment_id,
        ));
    }
    let staging = cache_root.join("staging/narration-worker").join(format!(
        "{}-{}",
        job.segment_id,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let output = staging.join("audio.wav");
    let request = WorkerRequest {
        protocol: super::identity::WORKER_PROTOCOL_VERSION.into(),
        request_id: job.segment_id.clone(),
        voice: engine.voice.clone(),
        text: job.segment.text.clone(),
        output: output.clone(),
    };
    let mut invocation = Err(anyhow!("narration worker was not invoked"));
    for attempt in 0..MAX_SYNTHESIS_ATTEMPTS {
        if worker.is_none() {
            *worker = Some(PersistentWorker::start(command)?);
        }
        invocation = worker
            .as_mut()
            .expect("worker was started")
            .invoke(&request, engine, &output);
        if invocation.is_ok() {
            break;
        }
        *worker = None;
        let _ = std::fs::remove_file(&output);
        if attempt + 1 < MAX_SYNTHESIS_ATTEMPTS {
            warn!(segment = %job.segment_id, attempt = attempt + 1, "restarting narration worker after invocation failure");
        }
    }
    let result = invocation.and_then(|()| {
        let still_active = catalog
            .prose_publication(&job.book_id)?
            .is_some_and(|publication| publication.version == job.generation);
        if !still_active {
            return Ok(());
        }
        let size = std::fs::metadata(&output)?.len();
        if size > MAX_AUDIO_BYTES as u64 {
            return Err(anyhow!("narration worker produced oversized audio"));
        }
        finalize_clip(
            cache_root,
            &job.book_id,
            &job.generation,
            &job.segment_id,
            engine,
            &output,
            max_cache_bytes,
        )
        .map(|_| ())
    });
    let _ = std::fs::remove_dir_all(staging);
    result
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkerRequest {
    protocol: String,
    request_id: String,
    voice: String,
    text: String,
    output: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerResponse {
    protocol: String,
    request_id: String,
    status: String,
    engine: EngineDescriptor,
    #[serde(default)]
    error: Option<String>,
}

#[cfg_attr(test, allow(dead_code))]
fn validate_worker_response(
    response: WorkerResponse,
    request: &WorkerRequest,
    engine: &EngineDescriptor,
    output: &Path,
) -> Result<()> {
    if response.protocol != super::identity::WORKER_PROTOCOL_VERSION
        || response.request_id != request.request_id
        || response.engine != *engine
    {
        return Err(anyhow!("narration worker descriptor mismatch"));
    }
    if response.status != "ready" {
        return Err(anyhow!(
            "narration worker failed: {}",
            response.error.unwrap_or_else(|| "unknown error".into())
        ));
    }
    if !output.is_file() {
        return Err(anyhow!("narration worker did not produce audio"));
    }
    Ok(())
}

pub fn clip_exists(cache_root: &Path, book_id: &str, generation: &str, segment_id: &str) -> bool {
    clip_root(cache_root, book_id, generation, segment_id)
        .join("audio.wav")
        .is_file()
}
