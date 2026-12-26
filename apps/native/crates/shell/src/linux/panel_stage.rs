//! Linux seam for `panel_stage`.
//! macOS uses a transparent Core Animation child window for pointer-following
//! panel drag previews; Linux falls back cleanly to GPUI's built-in drag
//! preview because `Stage::new` returns `None`.
use crate::{layout::Rect, window_capture::Picture};
use pm_design::Tokens;
use std::{rc::Rc, time::Duration};

pub const LANDED: Duration = Duration::from_millis(380);
pub const FADE: f64 = 0.16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Plain,
    Live,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub key: String,
    pub rect: Rect,
    pub look: Look,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub cards: Vec<Card>,
    pub place: Option<Rect>,
    pub over: Option<String>,
    pub taken: bool,
}

pub struct Home {
    pub key: String,
    pub rect: Rect,
    pub viewer: bool,
    pub tab: Option<Tab>,
    pub tear: Option<Tear>,
}

pub struct Tear {
    pub strip: Rect,
    pub ground: u32,
    pub tabs: Vec<Staying>,
}

pub struct Staying {
    pub pictured: Rect,
    pub from: f32,
    pub to: f32,
}

pub struct Tab {
    pub strip: Rect,
    pub title: String,
    pub width: f32,
    pub size: f32,
    pub radius: f32,
    pub ground: u32,
    pub ink: u32,
}

pub struct Landing {
    pub id: String,
    pub moving: Vec<String>,
    pub strip: bool,
    pub joins: bool,
}

pub struct Stage {
    pub serial: u64,
    pub landing: Option<Landing>,
    pub scene: Scene,
    pub refreshing: bool,
    pub laid: u64,
    pub ready: bool,
    pub based: bool,
}

impl Stage {
    pub fn new(
        _picture: Option<&Picture>,
        _t: &Tokens,
        _area: Rect,
        _home: Vec<Home>,
        _held: Option<(Home, (f32, f32))>,
    ) -> Option<Self> {
        None
    }

    pub fn has(&self, _key: &str) -> bool {
        false
    }

    pub fn lift(&mut self, _at: (f32, f32)) {}

    pub fn hold(&mut self, _shown: bool) {}

    pub fn show(&mut self, scene: Scene, _glide: bool) {
        self.scene = scene;
    }

    pub fn land(&mut self, _to: Rect, _speed: (f32, f32)) {}

    pub fn forget_arrival(&mut self) {}

    pub fn arrive(&mut self, _foreseen: bool) {}

    pub fn picture(
        &mut self,
        _picture: &Rc<Picture>,
        _cards: Vec<(String, Rect)>,
        _held: Option<Rect>,
        _seconds: f64,
    ) {
    }

    pub fn leave(&self) {}
}
