//! Fake OS backends: a fixture frame, a scripted window list and
//! accessibility tree, an input recorder. They never touch the real screen,
//! pointer or keyboard, so the whole engine is testable offline.

use std::cell::RefCell;
use std::rc::Rc;

use crate::backend::{Accessibility, AxAction, Backends, Capture, Frame, Input, UserInput};
use crate::engine::Engine;
use crate::plan::{Held, PlannedEvent};
use crate::privacy::{AxNode, Process, ProcessProbe, Target, View, WindowInfo};
use crate::safety::UserEvent;
use crate::types::{AxElement, Mode};

/// 1280x800 JPEG: white, a blue button-sized block in the middle.
pub const FIXTURE_JPEG: &[u8] = include_bytes!("../fixtures/frame.jpg");
pub const FIXTURE_SIZE: [u32; 2] = [1280, 800];
pub const APP: Process = Process {
    pid: 42,
    start_time: 1000,
};
pub const WINDOW: i64 = 10;

/// The state behind every fake, to script and inspect from a test.
#[derive(Default)]
pub struct State {
    pub windows: Vec<WindowInfo>,
    pub tree: Vec<AxNode>,
    /// The tree after the next `act` or `post` (a dialog that opens, say).
    pub next_tree: Option<Vec<AxNode>>,
    pub acted: Vec<(String, AxAction)>,
    pub posted: Vec<(Mode, PlannedEvent)>,
    pub held: Held,
    pub released: Vec<Vec<String>>,
    pub activated: u32,
    pub grabs: u32,
    pub user: Vec<UserEvent>,
    /// What the user does during the next `act` or `post`.
    pub next_user: Vec<UserEvent>,
    pub watching: bool,
    /// Make the next post stop after this many events, as Windows may.
    pub fail_after: Option<usize>,
    pub dead: bool,
}

#[derive(Clone)]
pub struct Fakes(pub Rc<RefCell<State>>);

/// A window of the fake app at 100,50, the size of half the fixture frame.
pub fn window() -> WindowInfo {
    WindowInfo {
        id: WINDOW,
        owner: APP,
        app: "fixture".into(),
        title: "Fixture".into(),
        root: WINDOW,
        thread: 1,
        rect: [100.0, 50.0, 640.0, 400.0],
        on_screen: true,
        minimized: false,
        foreground: false,
        listed: true,
        transient: false,
        terminal: false,
        hosts_agent: false,
    }
}

/// A node of the fake app, rect in frame pixels.
pub fn node(role: &str, title: &str, rect: [i64; 4]) -> AxNode {
    AxNode {
        role: role.into(),
        title: (!title.is_empty()).then(|| title.into()),
        enabled: true,
        rect,
        ..Default::default()
    }
}

/// An engine on fakes, with one window holding `tree`.
pub fn engine(tree: Vec<AxNode>) -> (Engine, Fakes) {
    let f = Fakes(Rc::new(RefCell::new(State {
        windows: vec![window()],
        tree,
        ..Default::default()
    })));
    let engine = Engine::new(Backends {
        capture: Box::new(f.clone()),
        ax: Box::new(f.clone()),
        input: Box::new(f.clone()),
        user: Box::new(f.clone()),
        probe: Box::new(f.clone()),
    });
    (engine, f)
}

impl Fakes {
    fn turn(&self) {
        let mut s = self.0.borrow_mut();
        if let Some(t) = s.next_tree.take() {
            s.tree = t;
        }
        let user = std::mem::take(&mut s.next_user);
        s.user.extend(user);
    }

    fn release_with(&self, ups: Vec<PlannedEvent>) -> Vec<String> {
        let mut s = self.0.borrow_mut();
        let names = s.held.names();
        if !names.is_empty() {
            let mode = s.posted.last().map_or(Mode::Drive, |(m, _)| *m);
            s.posted.extend(ups.into_iter().map(|e| (mode, e)));
            s.held.clear();
            s.released.push(names.clone());
        }
        names
    }
}

impl Capture for Fakes {
    fn windows(&self) -> Vec<WindowInfo> {
        self.0.borrow().windows.clone()
    }
    fn screen(&self) -> [f64; 4] {
        [0.0, 0.0, 1920.0, 1080.0]
    }
    fn grab(&mut self, view: &View) -> Result<Frame, String> {
        self.0.borrow_mut().grabs += 1;
        Ok(Frame {
            jpeg: FIXTURE_JPEG.to_vec(),
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner: view.target.process,
        })
    }
    fn restore(&mut self, target: Target) -> Result<(), String> {
        for w in &mut self.0.borrow_mut().windows {
            if w.id == target.window {
                w.minimized = false;
                w.on_screen = true;
            }
        }
        Ok(())
    }
}

impl Accessibility for Fakes {
    fn tree(&mut self, _: &View, _: [u32; 2]) -> Result<Vec<AxNode>, String> {
        Ok(self.0.borrow().tree.clone())
    }
    fn act(&mut self, el: &AxElement, action: &AxAction, _: bool) -> Result<&'static str, String> {
        self.0.borrow_mut().acted.push((el.name().to_string(), action.clone()));
        self.turn();
        Ok(match action {
            AxAction::Press => "pressed",
            AxAction::Focus => "focused",
            AxAction::Insert(_) => "typed",
            AxAction::Replace(_) => "set",
        })
    }
}

impl Input for Fakes {
    fn post(&mut self, events: &[PlannedEvent], mode: Mode, _: Target) -> Result<&'static str, String> {
        assert!(mode != Mode::DryRun, "a dry run must never reach an input backend");
        let cut = self.0.borrow_mut().fail_after.take();
        for e in events.iter().take(cut.unwrap_or(usize::MAX)) {
            let mut s = self.0.borrow_mut();
            s.posted.push((mode, e.clone()));
            s.held.apply(e);
        }
        if cut.is_some_and(|n| n < events.len()) {
            return Err("input: blocked part way (fake)".into());
        }
        self.turn();
        Ok("posted")
    }
    fn activate(&mut self, _: Target) -> Result<(), String> {
        self.0.borrow_mut().activated += 1;
        Ok(())
    }
    fn held(&self) -> Vec<String> {
        self.0.borrow().held.names()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let ups = self.0.borrow().held.release_events();
        Ok(self.release_with(ups))
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let ups = self.0.borrow().held.let_go_events();
        Ok(self.release_with(ups))
    }
}

impl UserInput for Fakes {
    fn start(&mut self) -> Result<(), String> {
        self.0.borrow_mut().watching = true;
        Ok(())
    }
    fn stop(&mut self) {
        self.0.borrow_mut().watching = false;
    }
    fn drain(&mut self) -> Vec<UserEvent> {
        std::mem::take(&mut self.0.borrow_mut().user)
    }
}

impl ProcessProbe for Fakes {
    fn start_time(&self, pid: u32) -> Option<u64> {
        (pid == APP.pid && !self.0.borrow().dead).then_some(APP.start_time)
    }
}
