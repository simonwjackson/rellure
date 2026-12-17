//! The `dragfilm` scene: a finger that drags the deck from the first item
//! to the second and the third, then back, so the rig can film the drag
//! on a window as wide as a tablet's (DIRECTION.md, "Deck covers"). The
//! events go through the window, as a real finger's do. Each press prints
//! `dragfilm press N at MS` (milliseconds since 1970) to stderr, so a take
//! can line its frames up with the finger.
use crate::Reader;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Timer, TimerMode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where each drag goes down and lets go, on a line 400 px down: first to
/// second, second to third, third to second, second to first, for a deck
/// of eight on a window 1707 px wide.
const DRAGS: [(f32, f32); 4] = [(400., 150.), (900., 650.), (850., 1100.), (800., 1050.)];
const Y: f32 = 400.;
/// The wait before the first drag, the finger's travel, how long it rests
/// before it lets go, and the wait after.
const START: Duration = Duration::from_millis(6000);
const TRAVEL: Duration = Duration::from_millis(300);
const REST: Duration = Duration::from_millis(100);
const AFTER: Duration = Duration::from_millis(900);

enum Touch {
    Down(usize),
    Move,
    Up,
}

/// The finger's events, each at its time from the start of the scene.
fn script() -> Vec<(Duration, Touch, f32)> {
    let mut events = vec![];
    let mut at = START;
    let step = Duration::from_millis(16);
    for (n, (from, to)) in DRAGS.into_iter().enumerate() {
        events.push((at, Touch::Down(n), from));
        let mut moved = step;
        while moved <= TRAVEL {
            let share = moved.as_secs_f32() / TRAVEL.as_secs_f32();
            events.push((at + moved, Touch::Move, from + (to - from) * share));
            moved += step;
        }
        events.push((at + TRAVEL + REST, Touch::Up, to));
        at += TRAVEL + REST + AFTER;
    }
    events
}

pub fn start(reader: &Reader) {
    let weak = reader.as_weak();
    let began = Instant::now();
    let mut events = script().into_iter().peekable();
    let timer = Box::leak(Box::new(Timer::default()));
    timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
        let Some(reader) = weak.upgrade() else {
            return;
        };
        let window = reader.window();
        while let Some((_, touch, x)) = events.next_if(|(at, _, _)| *at <= began.elapsed()) {
            let position = LogicalPosition::new(x, Y);
            let button = PointerEventButton::Left;
            let event = match touch {
                Touch::Down(n) => {
                    let ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default();
                    eprintln!("dragfilm press {n} at {}", ms.as_millis());
                    WindowEvent::PointerPressed { position, button }
                }
                Touch::Move => WindowEvent::PointerMoved { position },
                Touch::Up => WindowEvent::PointerReleased { position, button },
            };
            window.dispatch_event(event);
        }
    });
}
