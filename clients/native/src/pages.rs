//! The comic reader's glue. It asks the library for the manifest and the
//! pages of the comic that is open, decodes pages off the UI thread, and
//! hands Slint a plan per page and at most three pages to draw: the page in
//! view and its two neighbours. Everything else is released at once.
use crate::comic::{self, Held, Plan};
use crate::decode::{Decoded, Decoder, Slot};
use crate::home::Card;
use crate::pump::Pump;
use crate::shelf::Shelf;
use crate::{Fetch, Leaf, Notice as Words, PagePlan, Reader, Step};
use reader_library::{Artwork, Failure, Library, Page, Place, Reply, State};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;

/// Where one page of the window is on its way to the screen. A page on
/// screen keeps its place in the decoder's budget of three decoded pages,
/// and gives it back when it leaves the window.
enum Stage {
    Asked(Reply<Artwork>),
    Decoding,
    Shown { _slot: Option<Slot> },
    Missing,
}

/// The comic that is open.
struct Open {
    slot: usize,
    id: String,
    /// The `Item::content` the comic was opened in: every page turned here
    /// is saved for it, even after the shelf lists a replacement.
    content: String,
    /// Which opening this is: a page decoded for an earlier one is dropped.
    session: u64,
    at: u32,
    count: u32,
    held: Held<Stage>,
    manifest: Option<Reply<Vec<Page>>>,
    plans: Vec<Plan>,
    /// Pages whose plan is cut to one step because they could not be shown.
    missed: HashSet<u32>,
    /// The page the reader turned to, until it is on screen and its place
    /// is saved. A newer turn replaces it; a page that fails drops it.
    unsaved: Option<u32>,
}

pub struct Pages {
    reader: slint::Weak<Reader>,
    library: Arc<dyn Library>,
    pump: Rc<Pump>,
    shelf: Rc<Shelf>,
    plans: Rc<VecModel<PagePlan>>,
    leaves: Rc<VecModel<Leaf>>,
    decoder: Decoder<(u64, u32)>,
    sessions: Cell<u64>,
    open: RefCell<Option<Open>>,
}

impl Pages {
    pub fn new(
        reader: &Reader,
        library: Arc<dyn Library>,
        pump: Rc<Pump>,
        shelf: Rc<Shelf>,
    ) -> Rc<Self> {
        let pages = Rc::new(Self {
            reader: reader.as_weak(),
            library,
            pump,
            shelf,
            plans: Default::default(),
            leaves: Default::default(),
            decoder: Decoder::bounded(comic::HELD_MOST),
            sessions: Cell::new(0),
            open: RefCell::new(None),
        });
        reader.set_plans(ModelRc::from(pages.plans.clone()));
        reader.set_leaves(ModelRc::from(pages.leaves.clone()));
        let me: Weak<Self> = Rc::downgrade(&pages);
        pages
            .pump
            .add(move || me.upgrade().is_some_and(|p| p.poll()));
        pages
    }

    /// Open the comic of `card` on its saved page. Runs before the reader
    /// opens, so the page in view and its plan are set when Slint reads them.
    pub fn open(&self, card: &Card) {
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        self.close();
        self.sessions.set(self.sessions.get() + 1);
        let count = card.pages.max(1);
        let open = Open {
            slot: card.slot,
            id: card.id.clone(),
            content: card.content.clone(),
            session: self.sessions.get(),
            at: card.page,
            count,
            held: Held::new(count),
            manifest: Some(self.library.manifest(&card.id, &card.content)),
            plans: vec![Plan::blank(); count as usize],
            missed: HashSet::new(),
            unsaved: None,
        };
        self.plans
            .set_vec(open.plans.iter().map(plan_row).collect::<Vec<_>>());
        reader.set_page_count(count as i32);
        reader.set_at(card.page as i32);
        *self.open.borrow_mut() = Some(open);
        self.show(card.page);
        // A library that answers at once shows its pages with no blank frame.
        self.poll();
    }

    /// The reader turned to `page`: move the window, and save the place as
    /// soon as the page is on screen: at once when it is held, and when it
    /// comes when it is still asked for or being decoded. A page that
    /// cannot be fetched never moves the saved place (R22), and neither
    /// does a page the reader left before it came.
    pub fn turned(&self, page: u32) {
        self.show(page);
        if let Some(open) = self.open.borrow_mut().as_mut() {
            open.unsaved = Some(page);
        }
        self.poll();
    }

    /// Save the place of the page the reader turned to, if it is on screen
    /// now. A page that cannot be shown gives the save up.
    fn settle(&self, open: &mut Open) {
        let Some(page) = open.unsaved else { return };
        match open.held.get_mut(page) {
            Some(Stage::Asked(_) | Stage::Decoding) => {}
            Some(Stage::Shown { .. }) => {
                open.unsaved = None;
                self.shelf
                    .turn(open.slot, &open.content, Place::Comic { page });
            }
            Some(Stage::Missing) | None => open.unsaved = None,
        }
    }

    /// The reader closed: let every page go.
    pub fn close(&self) {
        *self.open.borrow_mut() = None;
        self.decoder.forget_all();
        self.leaves.set_vec(vec![]);
    }

    /// Move the window to `at`: release what left it, ask for what entered.
    fn show(&self, at: u32) {
        let mut open = self.open.borrow_mut();
        let Some(open) = open.as_mut() else { return };
        open.at = at;
        let (left, new) = open.held.turn(at);
        for (page, _) in left {
            self.decoder.forget(&(open.session, page));
            if let Some(row) = self.leaf_row(page) {
                self.leaves.remove(row);
            }
        }
        for page in new {
            // A page that was missing gets another try, with all its steps.
            if open.missed.remove(&page) {
                let plan = plan_row(&open.plans[page as usize - 1]);
                self.plans.set_row_data(page as usize - 1, plan);
            }
            let reply = self.library.page(&open.id, &open.content, page);
            open.held.put(page, Stage::Asked(reply));
            self.leaves.push(Leaf {
                index: page as i32 - 1,
                state: Fetch::Waiting,
                ..Default::default()
            });
        }
        self.pump.wake();
    }

    fn poll(&self) -> bool {
        let mut grown = None;
        let waits = {
            let mut open = self.open.borrow_mut();
            let Some(open) = open.as_mut() else {
                self.decoder.take();
                return self.decoder.busy();
            };
            match open.manifest.as_ref().map(Reply::poll) {
                Some(State::Loading) | None => {}
                Some(State::Failed(_)) => open.manifest = None,
                Some(State::Ready(manifest)) => {
                    open.manifest = None;
                    grown = self.plan(open, &manifest);
                }
            }
            let mut waits = open.manifest.is_some();
            let mut failed = vec![];
            for (page, stage) in open.held.iter_mut() {
                let Stage::Asked(reply) = stage else { continue };
                match reply.poll() {
                    State::Loading => waits = true,
                    State::Ready(bytes) => {
                        self.decoder.ask((open.session, page), bytes, None);
                        *stage = Stage::Decoding;
                    }
                    State::Failed(failure) => failed.push((page, Some(failure))),
                }
            }
            for ((session, page), decoded) in self.decoder.take() {
                if session != open.session {
                    continue;
                }
                let Some(stage @ Stage::Decoding) = open.held.get_mut(page) else {
                    continue;
                };
                let Some(Decoded { image, slot }) = decoded else {
                    failed.push((page, None));
                    continue;
                };
                *stage = Stage::Shown { _slot: slot };
                self.paint(page, |leaf| {
                    leaf.state = Fetch::Ready;
                    leaf.picture = Image::from_rgb8(image);
                });
            }
            for (page, failure) in failed {
                self.miss(open, page, failure.as_ref());
            }
            self.settle(open);
            waits
        };
        if let Some(at) = grown {
            self.show(at);
        }
        waits || self.decoder.busy()
    }

    /// The manifest came: every page gets its shape and its steps. A page
    /// that is missing keeps its one step. Returns the page in view when
    /// the manifest lists more pages than the catalog said, so the window
    /// can take in a new neighbour.
    fn plan(&self, open: &mut Open, manifest: &[Page]) -> Option<u32> {
        let listed = manifest.iter().map(|page| page.number).max().unwrap_or(0);
        let grown = listed > open.count;
        open.count = open.count.max(listed);
        open.plans = comic::plans(open.count, manifest);
        let mut rows: Vec<PagePlan> = open.plans.iter().map(plan_row).collect();
        for &page in &open.missed {
            rows[page as usize - 1] = plan_row(&missing_plan(&open.plans[page as usize - 1]));
        }
        self.plans.set_vec(rows);
        if !grown {
            return None;
        }
        open.held.grow(open.count);
        if let Some(reader) = self.reader.upgrade() {
            reader.set_page_count(open.count as i32);
        }
        Some(open.at)
    }

    /// A page cannot be shown: say why in its place (R22), and make it one
    /// step, so a tap in panel mode moves on.
    fn miss(&self, open: &mut Open, page: u32, failure: Option<&Failure>) {
        if let Some(stage) = open.held.get_mut(page) {
            *stage = Stage::Missing;
        }
        open.missed.insert(page);
        let plan = missing_plan(&open.plans[page as usize - 1]);
        self.plans.set_row_data(page as usize - 1, plan_row(&plan));
        let said = comic::missing(failure);
        self.paint(page, |leaf| {
            leaf.state = Fetch::Missing;
            leaf.words = Words {
                title: said.title.into(),
                body: said.body.into(),
                lines: Default::default(),
            };
        });
    }

    fn leaf_row(&self, page: u32) -> Option<usize> {
        self.leaves
            .iter()
            .position(|leaf| leaf.index == page as i32 - 1)
    }

    fn paint(&self, page: u32, change: impl FnOnce(&mut Leaf)) {
        let Some(row) = self.leaf_row(page) else {
            return;
        };
        if let Some(mut leaf) = self.leaves.row_data(row) {
            change(&mut leaf);
            self.leaves.set_row_data(row, leaf);
        }
    }
}

fn missing_plan(plan: &Plan) -> Plan {
    Plan {
        ratio: plan.ratio,
        steps: vec![comic::WHOLE],
    }
}

fn plan_row(plan: &Plan) -> PagePlan {
    let step = |step: &comic::Step| Step {
        x: step.x,
        y: step.y,
        w: step.w,
        h: step.h,
        whole: step.whole,
    };
    PagePlan {
        ratio: plan.ratio,
        steps: ModelRc::new(VecModel::from(
            plan.steps.iter().map(step).collect::<Vec<_>>(),
        )),
    }
}
