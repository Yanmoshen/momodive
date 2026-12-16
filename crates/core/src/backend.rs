//! The OS seams. `momodive-windows` implements them for real; [`crate::fakes`]
//! implements them for tests.

use crate::plan::PlannedEvent;
use crate::privacy::{AxNode, Process, ProcessProbe, Target, View, WindowInfo};
use crate::safety::UserEvent;
use crate::types::{AxElement, Mode};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from.
    pub owner: Process,
}

pub trait Capture {
    /// Visible top-level windows, topmost first.
    fn windows(&self) -> Vec<WindowInfo>;
    /// The virtual screen, `[x, y, w, h]` in pixels.
    fn screen(&self) -> [f64; 4];
    /// Capture the view: only its own windows, black elsewhere. Works while
    /// other windows cover them.
    fn grab(&mut self, view: &View) -> Result<Frame, String>;
    /// Show a minimized window without activating it.
    fn restore(&mut self, target: Target) -> Result<(), String>;
    /// Close every open capture; the next `grab` opens what it needs.
    fn release(&mut self) {}
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    /// Add at the end of the field.
    Insert(String),
    /// Replace the field's whole text.
    Replace(String),
}

pub trait Accessibility {
    /// The accessibility trees of the view's windows, rects in pixels of a
    /// `frame` of it. Nothing outside those windows is read.
    fn tree(&mut self, view: &View, frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Act on an element of the last `tree` without the pointer. `drive`
    /// allows actions that bring the window to the front. Returns how it was
    /// done, for the report.
    fn act(&mut self, element: &AxElement, action: &AxAction, drive: bool) -> Result<&'static str, String>;
}

pub trait Input {
    /// Post events. Background mode delivers to the target only and never
    /// moves the pointer; drive mode posts system input, kept on the target.
    fn post(&mut self, events: &[PlannedEvent], mode: Mode, target: Target) -> Result<&'static str, String>;
    /// Bring the target to the front, for drive mode.
    fn activate(&mut self, target: Target) -> Result<(), String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`).
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. A
    /// post that fails part way also releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does: a held mouse button first goes back to where it
    /// went down (`Held::let_go_events`), so nothing it was dragged onto fires.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
}

/// Sees the user's own mouse and keyboard input while the agent acts.
pub trait UserInput {
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    /// Everything the user did since the last call.
    fn drain(&mut self) -> Vec<UserEvent>;
}

/// Every OS seam the engine needs.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub user: Box<dyn UserInput>,
    pub probe: Box<dyn ProcessProbe>,
}
