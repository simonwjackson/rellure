//! Files dropped on the window. winit 0.30 hands dropped files over on
//! X11, macOS and Windows only, so on Wayland the reader listens itself: a
//! data device of its own on the window's connection, on its own event
//! queue and thread (as Slint's clipboard does). It takes `text/uri-list`
//! offers, shows the drop frame while files are held over the window, and
//! hands the local paths to `deliver` on the UI thread.
mod uri;

use crate::Reader;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::io::Read;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};

const URI_LIST: &str = "text/uri-list";
/// How long the window may take to appear before drops are given up.
const WINDOW_PATIENCE: Duration = Duration::from_secs(10);

type Deliver = Box<dyn Fn(Vec<PathBuf>)>;

thread_local! {
    /// Where dropped files go, on the UI thread.
    static DELIVER: RefCell<Option<Deliver>> = const { RefCell::new(None) };
}

/// Take files dropped on `reader`'s window, once it is shown.
pub fn attach(reader: &Reader, deliver: impl Fn(Vec<PathBuf>) + 'static) {
    DELIVER.with(|slot| *slot.borrow_mut() = Some(Box::new(deliver)));
    let weak = reader.as_weak();
    let started = std::time::Instant::now();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(100),
        move || {
            if found(&weak) || started.elapsed() > WINDOW_PATIENCE {
                WAITING.with(|waiting| waiting.borrow().iter().for_each(slint::Timer::stop));
            }
        },
    );
    WAITING.with(|waiting| *waiting.borrow_mut() = Some(timer));
}

thread_local! {
    /// Looks for the window until it is shown.
    static WAITING: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// True once the window is shown: then drops are taken on Wayland, and
/// left to winit elsewhere.
fn found(weak: &slint::Weak<Reader>) -> bool {
    let Some(reader) = weak.upgrade() else {
        return true;
    };
    let handle = reader.window().window_handle();
    // Unavailable until the window is shown.
    let Ok(display) = handle.display_handle() else {
        return false;
    };
    match display.as_raw() {
        RawDisplayHandle::Wayland(wayland) => {
            listen(wayland.display.as_ptr() as usize, reader.as_weak());
            true
        }
        // Not Wayland: winit hands drops over itself, or not at all.
        _ => true,
    }
}

/// Start the listening thread on the window's Wayland connection.
fn listen(display: usize, reader: slint::Weak<Reader>) {
    let spawned = std::thread::Builder::new()
        .name("drop".into())
        .spawn(move || {
            if let Err(error) = run(display, reader) {
                tracing::warn!(%error, "files cannot be dropped on this window");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "files cannot be dropped on this window");
    }
}

fn run(display: usize, reader: slint::Weak<Reader>) -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: the display is the window's live connection; libwayland lets
    // several event queues share it, each read and dispatched on its own.
    let backend =
        unsafe { wayland_client::backend::Backend::from_foreign_display(display as *mut _) };
    let connection = Connection::from_backend(backend);
    let (globals, mut queue) = registry_queue_init::<Drops>(&connection)?;
    let handle = queue.handle();
    let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ())?;
    let seat: WlSeat = globals.bind(&handle, 1..=1, ())?;
    let _device = manager.get_data_device(&seat, &handle, ());
    let mut drops = Drops {
        connection: connection.clone(),
        reader,
        offers: Vec::new(),
        held: None,
    };
    loop {
        queue.blocking_dispatch(&mut drops)?;
    }
}

/// The offers the compositor announced, with the types each can give, and
/// the one held over the window, with whether it carries files.
struct Drops {
    connection: Connection,
    reader: slint::Weak<Reader>,
    offers: Vec<(WlDataOffer, Vec<String>)>,
    held: Option<(WlDataOffer, bool)>,
}

impl Drops {
    fn dropping(&self, on: bool) {
        let _ = self
            .reader
            .upgrade_in_event_loop(move |reader| reader.set_dropping(on));
    }

    fn forget(&mut self, offer: &WlDataOffer) {
        self.offers.retain(|(known, _)| known != offer);
        offer.destroy();
    }

    /// Read the held offer's URI list and hand its files to the UI thread.
    fn take(&mut self, offer: &WlDataOffer) -> std::io::Result<()> {
        let mut ends = [0; 2];
        // SAFETY: pipe2 writes two new descriptors into `ends`.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both descriptors are new and owned only here.
        let (read, write) =
            unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        offer.receive(URI_LIST.into(), write.as_fd());
        self.connection.flush().map_err(std::io::Error::other)?;
        drop(write);
        let mut list = String::new();
        std::fs::File::from(read).read_to_string(&mut list)?;
        offer.finish();
        let files = uri::paths(&list);
        if !files.is_empty() {
            let _ = slint::invoke_from_event_loop(move || {
                DELIVER.with(|deliver| {
                    if let Some(deliver) = deliver.borrow().as_ref() {
                        deliver(files);
                    }
                });
            });
        }
        Ok(())
    }
}

impl Dispatch<WlDataDevice, ()> for Drops {
    fn event(
        drops: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => drops.offers.push((id, Vec::new())),
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                let files = drops
                    .offers
                    .iter()
                    .any(|(known, types)| *known == offer && types.iter().any(|t| t == URI_LIST));
                match files {
                    true => {
                        offer.accept(serial, Some(URI_LIST.into()));
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    false => offer.accept(serial, None),
                }
                drops.dropping(files);
                drops.held = Some((offer, files));
            }
            wl_data_device::Event::Leave => {
                if let Some((offer, _)) = drops.held.take() {
                    drops.forget(&offer);
                }
                drops.dropping(false);
            }
            wl_data_device::Event::Drop => {
                if let Some((offer, files)) = drops.held.take() {
                    if files {
                        if let Err(error) = drops.take(&offer) {
                            tracing::warn!(%error, "could not read the dropped files");
                        }
                    }
                    drops.forget(&offer);
                }
                drops.dropping(false);
            }
            // The clipboard's offers are the clipboard's business.
            wl_data_device::Event::Selection { id: Some(offer) } => drops.forget(&offer),
            _ => {}
        }
    }

    event_created_child!(Drops, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for Drops {
    fn event(
        drops: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if let Some((_, types)) = drops.offers.iter_mut().find(|(known, _)| known == offer) {
                types.push(mime_type);
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Drops {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDeviceManager, ()> for Drops {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for Drops {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
