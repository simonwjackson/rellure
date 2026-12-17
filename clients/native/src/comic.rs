//! Comic reading as pure rules: the steps of panel mode (D5), the pages the
//! reader may hold (D12), and what a page that cannot be fetched says (R22).
//! How large a step is drawn (D6) depends on the window and stays in Slint.
use crate::notice::{self, Notice};
use reader_library::{Failure, Page, Panel, Panels};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

/// One step of panel mode, as shares of the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub whole: bool,
}

const fn step(x: f32, y: f32, w: f32, h: f32, whole: bool) -> Step {
    Step { x, y, w, h, whole }
}

pub const WHOLE: Step = step(0., 0., 1., 1., true);
/// The two half-page bands of a page whose boxes are not trusted. They
/// overlap, so a line of lettering at the middle is whole in one of them.
pub const BANDS: [Step; 2] = [
    step(0., 0., 1., 0.52, false),
    step(0., 0.48, 1., 0.52, false),
];
/// A box at least this large on both sides shows what the whole page shows.
const FULL: f32 = 0.96;
/// Height over width of a page whose size is not known yet.
const USUAL_RATIO: f32 = 1.5;

/// The steps of one page: the whole page first, then its trusted panels in
/// reading order, or the two bands when its boxes are not trusted or the
/// page is not analysed. A panel that is the whole page adds no step, so a
/// cover is one step.
pub fn steps(panels: &Panels) -> Vec<Step> {
    let boxes: Vec<Step> = match panels {
        Panels::Trusted(boxes) => boxes.iter().filter_map(inside).collect(),
        Panels::NotTrusted | Panels::NotAnalysed => vec![],
    };
    let mut steps = vec![WHOLE];
    match boxes.is_empty() {
        true => steps.extend(BANDS),
        false => steps.extend(boxes.iter().filter(|b| b.w < FULL || b.h < FULL)),
    }
    steps
}

/// A box cut to the page. `None` when nothing of it is on the page.
fn inside(panel: &Panel) -> Option<Step> {
    let (x, y) = (panel.x.clamp(0., 1.), panel.y.clamp(0., 1.));
    let w = (panel.x + panel.w).clamp(0., 1.) - x;
    let h = (panel.y + panel.h).clamp(0., 1.) - y;
    (w > 0. && h > 0.).then_some(step(x, y, w, h, false))
}

/// What panel mode needs of one page: its shape and its steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub ratio: f32,
    pub steps: Vec<Step>,
}

impl Plan {
    /// A page the reader knows nothing of yet, or cannot show: one step.
    pub fn blank() -> Self {
        Self {
            ratio: USUAL_RATIO,
            steps: vec![WHOLE],
        }
    }
}

/// One plan per page of a comic of `count` pages. A page the manifest does
/// not list is blank.
pub fn plans(count: u32, manifest: &[Page]) -> Vec<Plan> {
    let mut plans = vec![Plan::blank(); count as usize];
    for page in manifest {
        let Some(plan) = (page.number as usize)
            .checked_sub(1)
            .and_then(|i| plans.get_mut(i))
        else {
            continue;
        };
        if page.width > 0 && page.height > 0 {
            plan.ratio = page.height as f32 / page.width as f32;
        }
        plan.steps = steps(&page.panels);
    }
    plans
}

/// The most decoded pages the reader has alive (D12, R9): the page in view
/// and its two neighbours, whether a page is being decoded, waits to be
/// shown, or is on screen.
pub const HELD_MOST: usize = 3;

/// The pages the reader may hold decoded: the page in view and its two
/// neighbours. Never more than three.
pub fn window(at: u32, count: u32) -> RangeInclusive<u32> {
    let at = at.clamp(1, count.max(1));
    at.saturating_sub(1).max(1)..=(at + 1).min(count.max(1))
}

/// What the reader holds for each page of the window. `turn` moves the
/// window: it gives back what left it, and names what entered it, the page
/// in view first.
#[derive(Debug)]
pub struct Held<T> {
    count: u32,
    pages: BTreeMap<u32, T>,
}

impl<T> Held<T> {
    pub fn new(count: u32) -> Self {
        Self {
            count,
            pages: BTreeMap::new(),
        }
    }

    pub fn turn(&mut self, at: u32) -> (Vec<(u32, T)>, Vec<u32>) {
        let keep = window(at, self.count);
        let gone: Vec<u32> = self
            .pages
            .keys()
            .filter(|n| !keep.contains(n))
            .copied()
            .collect();
        let left = gone
            .into_iter()
            .filter_map(|n| Some((n, self.pages.remove(&n)?)))
            .collect();
        let near = [at, at + 1, at.saturating_sub(1)];
        let new = near
            .into_iter()
            .filter(|n| keep.contains(n) && !self.pages.contains_key(n));
        (left, new.collect())
    }

    /// The comic has more pages than was known: the window may reach them.
    pub fn grow(&mut self, count: u32) {
        self.count = self.count.max(count);
    }

    pub fn put(&mut self, page: u32, value: T) {
        self.pages.insert(page, value);
    }

    pub fn get_mut(&mut self, page: u32) -> Option<&mut T> {
        self.pages.get_mut(&page)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (u32, &mut T)> {
        self.pages.iter_mut().map(|(n, value)| (*n, value))
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pages.len()
    }
}

/// What the reader says in place of a page it cannot show. `None` is a page
/// that came and could not be decoded.
pub fn missing(failure: Option<&Failure>) -> Notice {
    notice::missing("page", failure)
}

#[cfg(test)]
#[path = "comic_tests.rs"]
mod tests;
