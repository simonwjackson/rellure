//! Plays a WAV through an audio-only mpv subprocess, off the UI thread.
//!
//! The program is an absolute path, so no search path picks it. No shell
//! runs. mpv reads only its standard input, with no config, scripts or
//! stream fetchers, so it opens no file or network address of its own. One
//! thread per playback starts the child, writes the WAV, and waits for it to
//! end or for a stop. A stop kills and reaps the child before the playback
//! reports Stopped; dropping a Playback stops it the same way.
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

/// How often the playback thread looks for an exit or a stop.
const TICK: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AudioOutput {
    /// mpv's default device.
    System,
    /// No device: decode at real time and discard. For tests on hosts
    /// without sound.
    Null,
}

#[derive(Debug, PartialEq)]
pub enum PlayerError {
    /// The program is not an absolute path to a file.
    NotAbsolute,
}

#[derive(Clone, Debug)]
pub struct Player {
    program: PathBuf,
    args: Vec<OsString>,
    #[cfg(test)]
    env: Vec<(OsString, OsString)>,
}

impl Player {
    pub fn mpv(program: impl Into<PathBuf>, output: AudioOutput) -> Result<Self, PlayerError> {
        let program = program.into();
        if !program.is_absolute() || !program.is_file() {
            return Err(PlayerError::NotAbsolute);
        }
        let mut args: Vec<OsString> = [
            "--no-config",
            "--no-terminal",
            "--really-quiet",
            "--idle=no",
            "--force-window=no",
            "--video=no",
            "--audio-display=no",
            "--ytdl=no",
            "--load-scripts=no",
            "--input-default-bindings=no",
            "--save-position-on-quit=no",
            "--resume-playback=no",
            "--demuxer=lavf",
            "--demuxer-lavf-format=wav",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        if output == AudioOutput::Null {
            args.push("--ao=null".into());
        }
        args.extend(["--".into(), "-".into()]);
        Ok(Self {
            program,
            args,
            #[cfg(test)]
            env: Vec::new(),
        })
    }

    /// Any program, for the harness: it gets the WAV on its standard input.
    #[cfg(test)]
    pub fn command(program: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(OsString::from).collect(),
            env: env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect(),
        }
    }

    #[cfg(test)]
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    #[cfg(test)]
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// Returns at once; the child starts on the playback thread.
    pub fn play(&self, wav: Arc<[u8]>) -> Playback {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(test)]
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        // The kernel kills the player if the thread that started it dies
        // first, so a reader that exits leaves no sound playing.
        // SAFETY: prctl is async-signal-safe and touches no Rust state.
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let (stop, stops) = mpsc::channel();
        let (ends, ended) = mpsc::channel();
        let pid = Arc::new(AtomicU32::new(0));
        let shown = pid.clone();
        // A thread that cannot start drops `ends`, which poll reads as Failed.
        let _ = thread::Builder::new()
            .name("narration-player".into())
            .spawn(move || {
                let _ = ends.send(run(command, wav, &stops, &shown));
            });
        Playback {
            stop,
            ended,
            #[cfg(test)]
            pid,
            last: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ended {
    /// The player played the whole WAV and exited.
    Finished,
    /// A stop killed and reaped the player.
    Stopped,
    /// The player could not start or exited with an error.
    Failed,
}

pub struct Playback {
    stop: mpsc::Sender<()>,
    ended: mpsc::Receiver<Ended>,
    /// The player's process ID once started; read by checks only.
    #[cfg(test)]
    pid: Arc<AtomicU32>,
    last: Option<Ended>,
}

impl Playback {
    /// Asks the playback thread to kill and reap the player. Returns at once.
    pub fn stop(&self) {
        let _ = self.stop.send(());
    }
    /// None while the player runs.
    pub fn poll(&mut self) -> Option<Ended> {
        if self.last.is_none() {
            self.last = match self.ended.try_recv() {
                Ok(end) => Some(end),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Ended::Failed),
            };
        }
        self.last
    }
    /// The player's process ID once it has started, for checks.
    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        Some(self.pid.load(Ordering::SeqCst)).filter(|&p| p != 0)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(mut command: Command, wav: Arc<[u8]>, stops: &mpsc::Receiver<()>, pid: &AtomicU32) -> Ended {
    let Ok(mut child) = command.spawn() else {
        return Ended::Failed;
    };
    pid.store(child.id(), Ordering::SeqCst);
    // A killed child closes the pipe, so a blocked write ends with an error.
    let writer = child.stdin.take().map(|mut stdin| {
        thread::spawn(move || {
            let _ = stdin.write_all(&wav);
        })
    });
    let end = loop {
        match stops.recv_timeout(TICK) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                break Ended::Stopped;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ended::Finished,
                Ok(Some(_)) => break Ended::Failed,
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Ended::Failed;
                }
            },
        }
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    end
}
