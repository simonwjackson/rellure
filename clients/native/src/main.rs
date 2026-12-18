//! The composition root: it chooses the library and starts the window.
//!
//! `reader-native` reads the comics server through the live library.
//! `reader-native --fixture DIR [SCENE]` reads fixtures from DIR, for the
//! rig and for previews; no network is used.
//!
//! The live library is set by these variables, all optional:
//! `READER_SERVER` (the address used once, to ask to join the group),
//! `READER_SERVER_NAME` (how the reader names that server),
//! `READER_DEVICE_NAME` (this device's name in the group; the host name by
//! default), `READER_STORE` (the device's store folder) and `READER_LOG`
//! (what the library and the node layer log to stderr). With no
//! `READER_SERVER` and no library answering, the reader starts its own
//! (`local_library`, `READER_LIBRARY` names the server to run).
//! Files and folders named after the options are added to the library.
//!
//! Narration plays through the mpv at the absolute path `READER_MPV`, which
//! the Nix package pins. `READER_AUDIO=null` plays it to no device, for the
//! rig and tests. With no usable mpv, Listen says the build cannot play.
mod adding;
mod app;
mod book;
mod chapters;
mod comic;
mod decode;
mod drops;
mod home;
mod hyphen;
mod listening;
mod local_library;
mod narration;
mod notice;
mod page_point;
mod pages;
mod preview;
mod pump;
mod retention;
mod shelf;
mod trace;
mod typeset;

use local_library::LocalLibrary;
use reader_library::{Library, LiveConfig, LiveLibrary, OpenError, DEFAULT_SERVER};
use slint::ComponentHandle;
use std::path::PathBuf;
use std::sync::Arc;

slint::include_modules!();

/// A decoded page is tens of megabytes. glibc raises its own limit for
/// "large" as such buffers are freed, and then keeps them in its heap. A
/// fixed limit of 1 MB gives each one its own mapping, so a page the reader
/// lets go returns to the system at once.
#[cfg(target_env = "gnu")]
fn return_released_pages() {
    // SAFETY: mallopt only sets an allocator option; it is called once,
    // before any other thread exists.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20);
    }
}

#[cfg(not(target_env = "gnu"))]
fn return_released_pages() {}

/// The host part of a server address, for naming it and for its store folder.
fn host(server: &str) -> &str {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.split(['/', ':']).next().unwrap_or(rest)
}

/// A folder name for one server: its host and port, so two servers on one
/// host never share a store.
fn store_key(server: &str) -> String {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    let origin = rest.split('/').next().unwrap_or(rest);
    origin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// One store folder per server, under the user's data folder.
fn store(server: &str) -> PathBuf {
    if let Some(folder) = std::env::var_os("READER_STORE") {
        return PathBuf::from(folder);
    }
    local_library::data()
        .join("reader/library")
        .join(store_key(server))
}

/// The live library: the server `READER_SERVER` names, else the library
/// on this computer (`local`, when the reader started it).
fn live(local: Option<&LocalLibrary>) -> preview::Result<(Arc<dyn Library>, String)> {
    let server = std::env::var("READER_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.into());
    let name = match local {
        Some(_) => "your library".into(),
        None => std::env::var("READER_SERVER_NAME").unwrap_or_else(|_| host(&server).into()),
    };
    let folder = match local {
        Some(local) => local.store(),
        None => store(&server),
    };
    // The device's name in the group. The library's default is the host name.
    let mut config = LiveConfig::default();
    if let Ok(device) = std::env::var("READER_DEVICE_NAME") {
        config.name = Some(device);
    }
    retention::configure(&mut config, std::env::var_os("READER_CACHE_MIB"))?;
    let library = LiveLibrary::open(server, &folder, config).map_err(|failure| match failure {
        OpenError::StoreInUse => format!(
            "another reader is already using the store at {}; only one may run at a time",
            folder.display()
        ),
        OpenError::Unavailable => format!("cannot open the store at {}", folder.display()),
    })?;
    Ok((Arc::new(library), name))
}

/// The library and the node layer report through `tracing`: the code this
/// device shows while it waits to join, and why a link dropped. Send it to
/// stderr, so it lands in the unit's log. `READER_LOG` narrows or widens it.
fn log_to_stderr() {
    let filter = std::env::var("READER_LOG")
        .unwrap_or_else(|_| "warn,reader_library=info,reader_node=info".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

/// The narration player the environment names, if it names a usable one.
fn player() -> Option<narration::player::Player> {
    use narration::player::{AudioOutput, Player};
    let path = std::env::var_os("READER_MPV")?;
    let output = match std::env::var("READER_AUDIO").as_deref() {
        Ok("null") => AudioOutput::Null,
        _ => AudioOutput::System,
    };
    match Player::mpv(&path, output) {
        Ok(player) => Some(player),
        Err(error) => {
            tracing::warn!(?path, ?error, "narration is off: READER_MPV is unusable");
            None
        }
    }
}

fn main() -> preview::Result<()> {
    return_released_pages();
    let mut args = std::env::args().skip(1).peekable();
    let fixture = args.next_if(|arg| arg == "--fixture").is_some();
    let reader = Reader::new()?;
    let (_app, _local) = if fixture {
        let dir = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
        let scene = args.next().unwrap_or_else(|| "home".into());
        let (state, seed) = scene.split_once('@').unwrap_or((&scene, "bundle"));
        let library = preview::library(&dir, state, seed)?;
        let (weak, state) = (reader.as_weak(), state.to_string());
        let app = app::start(&reader, library, preview::PEER, player(), move || {
            if let Some(reader) = weak.upgrade() {
                preview::scene(&reader, &state);
            }
        });
        (app, None)
    } else {
        log_to_stderr();
        let local = LocalLibrary::start();
        let (library, name) = live(local.as_ref())?;
        let app = app::start(&reader, library.clone(), &name, player(), || {});
        if let Some(local) = &local {
            app.set_up_locally();
            local.admit(library);
        }
        // Files named on the command line, as "Open with" names them.
        app.add(args.map(PathBuf::from).collect());
        (app, local)
    };
    drops::attach(&reader, _app.on_files());
    let _trace = trace::start(&reader);
    reader.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{host, store_key};

    #[test]
    fn two_servers_on_one_host_get_two_stores() {
        assert_eq!(store_key("http://127.0.0.1:4288/"), "127.0.0.1_4288");
        assert_eq!(store_key("http://127.0.0.1:4299"), "127.0.0.1_4299");
        assert_eq!(
            store_key("https://reader.example.net"),
            "reader.example.net"
        );
    }

    #[test]
    fn the_host_of_a_server_address_names_it() {
        assert_eq!(host("https://reader.example.net"), "reader.example.net");
        assert_eq!(host("http://127.0.0.1:4288/"), "127.0.0.1");
        assert_eq!(host("hub"), "hub");
    }
}
