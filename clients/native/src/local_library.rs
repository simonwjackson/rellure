//! The library on this computer, for a reader with no other: when no
//! server is named and none answers, the reader starts the `comics-server`
//! it ships with, over folders in its own data folder, and lets itself in
//! through that server's control socket. The socket's folder is private
//! to the user (0700), so no other user can admit anything; remote readers
//! still pair with a code. The server stops when the reader exits.
use reader_library::{Devices, JoinState, Library, State};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where a local library answers; the reader's default server.
const PORT: u16 = 4288;
/// How long the reader waits to let itself in before it gives up. The
/// person still sees home, which tries again on its own.
const ADMIT_PATIENCE: Duration = Duration::from_secs(300);
/// How long the server has to stop on its own before it is killed.
const STOP_PATIENCE: Duration = Duration::from_secs(5);

pub struct LocalLibrary {
    child: Child,
    folder: PathBuf,
}

impl LocalLibrary {
    /// Start the bundled library unless `READER_SERVER` names one, a
    /// library already answers, or no bundled server is found.
    pub fn start() -> Option<Self> {
        if std::env::var_os("READER_SERVER").is_some() || answers() {
            return None;
        }
        let server = server()?;
        let folder = data().join("rellure/library");
        let (comics, books, cache) = (
            folder.join("comics"),
            folder.join("books"),
            folder.join("server"),
        );
        for dir in [&comics, &books, &cache] {
            if let Err(error) = std::fs::create_dir_all(dir) {
                tracing::error!(%error, dir = %dir.display(), "cannot make the local library's folders");
                return None;
            }
        }
        let mut command = Command::new(&server);
        command
            .arg("--root")
            .arg(&comics)
            .arg("--epub-root")
            .arg(&books)
            .arg("--cache")
            .arg(&cache)
            .arg("--web")
            .arg(folder.join("web"))
            .arg("--port")
            .arg(PORT.to_string())
            .env("COMICS_HOST", "127.0.0.1");
        // SAFETY: prctl only asks the kernel to signal the child when the
        // reader dies; it touches no memory of the parent.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT);
                Ok(())
            });
        }
        match command.spawn() {
            Ok(child) => {
                tracing::info!(server = %server.display(), folder = %folder.display(), "started the local library");
                Some(Self { child, folder })
            }
            Err(error) => {
                tracing::error!(%error, server = %server.display(), "cannot start the local library");
                None
            }
        }
    }

    /// The reader's own store for this library, apart from any other
    /// server's at the same address.
    pub fn store(&self) -> PathBuf {
        self.folder.join("reader")
    }

    /// Let this reader in once it waits with a code. Runs on its own thread
    /// until it is in, or `ADMIT_PATIENCE` passes.
    pub fn admit(&self, library: Arc<dyn Library>) {
        let socket = self.folder.join("server/node/control.sock");
        let spawned = std::thread::Builder::new()
            .name("local-admit".into())
            .spawn(move || admit_until_joined(library.as_ref(), &socket));
        if let Err(error) = spawned {
            tracing::error!(%error, "cannot start letting this reader in");
        }
    }
}

impl Drop for LocalLibrary {
    /// Stop the server as Ctrl-C would, so it closes its stores; kill it
    /// if it does not stop in time.
    fn drop(&mut self) {
        // SAFETY: kill only sends a signal to our own child process.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGINT);
        }
        let deadline = Instant::now() + STOP_PATIENCE;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn admit_until_joined(library: &dyn Library, socket: &Path) {
    let deadline = Instant::now() + ADMIT_PATIENCE;
    let mut admitted = String::new();
    while Instant::now() < deadline {
        let reply = library.devices();
        let answer = loop {
            match reply.poll() {
                State::Loading => std::thread::sleep(Duration::from_millis(50)),
                answer => break answer,
            }
        };
        match answer {
            State::Ready(Devices {
                join: JoinState::Joined,
                ..
            }) => return,
            State::Ready(Devices {
                join: JoinState::Waiting { code },
                ..
            }) if code != admitted => match admit(socket, &code) {
                Ok(()) => admitted = code,
                Err(error) => {
                    tracing::debug!(%error, "the local library cannot admit this reader yet")
                }
            },
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    tracing::warn!("this reader was not let into the local library in time");
}

/// One `Admit` command, in the control socket's own JSON.
fn admit(socket: &Path, code: &str) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    let command = serde_json::json!({ "Admit": { "code": code } });
    stream.write_all(command.to_string().as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    let reply: Result<String, String> =
        serde_json::from_str(&reply).map_err(std::io::Error::other)?;
    reply.map(|_| ()).map_err(std::io::Error::other)
}

/// True when something listens where a local library answers.
fn answers() -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], PORT));
    TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// The bundled server: `READER_LIBRARY`, else `comics-server` beside the
/// reader's own executable.
fn server() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("READER_LIBRARY") {
        return Some(PathBuf::from(path));
    }
    let beside = std::env::current_exe()
        .ok()?
        .parent()?
        .join("comics-server");
    beside.is_file().then_some(beside)
}

/// The user's data folder: `XDG_DATA_HOME`, else `~/.local/share`.
pub fn data() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
}
