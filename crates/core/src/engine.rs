//! The engine: look at a window, run lines in it. Freefall's `session.rs`
//! without the socket: one observation is its frame and element table, and a
//! batch of lines is its command queue.
//!
//! Every front end goes through here. [`Engine::observe`] captures one window
//! and reads its elements. [`Engine::act`] runs a batch of lines against an
//! observation; the first one that fails stops the batch. A planner uses the
//! same steps one line at a time: [`Engine::begin`], [`Engine::run`],
//! [`Engine::settled`].
//!
//! The engine lives on one thread (the OS backends are bound to it); see
//! [`crate::worker`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::{AxAction, Backends, Frame};
use crate::gate::guard::{Approver, Guard};
use crate::lines::{self, Line};
use crate::model::Space;
use crate::plan::{self, Mapping};
use crate::privacy::{self, MAX_LISTED, Table, Target, View, WindowInfo};
use crate::safety::{Decision, InputArbiter};
use crate::types::{AxElement, Mode, quote};

/// Observations that can still be acted on.
const KEEP_OBSERVATIONS: usize = 16;
/// Lines in one batch.
pub const MAX_LINES: usize = 20;
/// After acting, wait for the window to react and stop changing: at least
/// this long,
pub const SETTLE_MIN: Duration = Duration::from_millis(200);
/// looking again this often,
const SETTLE_STEP: Duration = Duration::from_millis(150);
/// and no longer than this (Freefall's `app_response_timeout_s`).
pub const SETTLE_MAX: Duration = Duration::from_millis(1500);
/// Why [`Mode::Drive`] is refused.
pub const REAL_INPUT_OFF: &str = "real mouse and keyboard input is off. Work in background mode, or ask the user to \
                                  turn it on in momodive's settings (\"real_input\": true)";
const WAIT_SLICE: Duration = Duration::from_millis(20);

/// One look at a window.
#[derive(Debug, Clone)]
pub struct Observation {
    /// Named by `act`, so a line always runs against what its author saw.
    pub id: u32,
    pub window: i64,
    pub app: String,
    pub title: String,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Every element, numbered from 1.
    pub elements: Vec<AxElement>,
    /// Password fields on screen (not listed).
    pub password_fields: usize,
    pub note: Option<String>,
}

/// Characters of a name or value in a list.
const LISTED_CHARS: usize = 60;

impl Observation {
    /// `#2 button "Search" @734,144` for the first elements, with the centre
    /// in `space`, and how many are not listed. App text is untrusted.
    pub fn element_lines(&self, space: Space) -> (Vec<String>, usize) {
        let line = |e: &AxElement| {
            let (mut cx, mut cy) = (e.x + e.w / 2, e.y + e.h / 2);
            if space == Space::Norm1000 {
                cx = cx * 1000 / i64::from(self.width.max(1));
                cy = cy * 1000 / i64::from(self.height.max(1));
            }
            let mut s = format!("#{} {}", e.n, named(e));
            if !e.enabled {
                s += " (disabled)";
            }
            if e.dialog.is_some() {
                s += " (in open dialog)";
            }
            format!("{s} @{cx},{cy}")
        };
        let lines = self.elements.iter().take(MAX_LISTED).map(line).collect();
        (lines, self.elements.len().saturating_sub(MAX_LISTED))
    }

    /// Names and values in one line, for a yes-or-no question about them.
    pub fn state_text(&self) -> String {
        let said = |e: &&AxElement| !e.name().is_empty() || e.value.as_deref().is_some_and(|v| !v.is_empty());
        let parts: Vec<String> = self.elements.iter().take(40).filter(said).map(named).collect();
        parts.join("; ")
    }
}

/// `field "Name" = "Ada"`
fn named(e: &AxElement) -> String {
    let mut s = e.role.clone();
    let name = e.name();
    if !name.is_empty() {
        s += &format!(" {}", quote(name, LISTED_CHARS));
    }
    if let Some(value) = e.value.as_deref().filter(|v| !v.is_empty() && *v != name) {
        s += &format!(" = {}", quote(value, LISTED_CHARS));
    }
    s
}

struct Seen {
    id: u32,
    target: Target,
    map: Mapping,
    /// Where the window was: a moved window makes every pixel wrong.
    rect: [f64; 4],
    table: Table,
}

pub struct ActRequest<'a> {
    /// The observation the lines were written against.
    pub observation: u32,
    pub lines: &'a [String],
    /// What the lines are for, in one sentence.
    pub purpose: &'a str,
    pub mode: Mode,
    /// Set from outside to stop the batch.
    pub cancel: &'a AtomicBool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineResult {
    pub line: String,
    /// How it was done and what it landed on, or why it was not.
    pub outcome: Result<String, String>,
}

#[derive(Debug)]
pub struct ActReport {
    /// One per line that was tried; the last may have failed.
    pub results: Vec<LineResult>,
    /// Lines after a failed one, which never ran.
    pub skipped: usize,
    /// The window afterwards.
    pub after: Result<Observation, String>,
}

impl ActReport {
    pub fn ok(&self) -> bool {
        self.skipped == 0 && self.results.iter().all(|r| r.outcome.is_ok())
    }
}

/// What every line of one batch shares.
pub struct Batch<'a> {
    pub observation: u32,
    pub target: Target,
    pub mode: Mode,
    pub purpose: &'a str,
    pub cancel: &'a AtomicBool,
    /// `notepad - notes.txt`
    pub window: String,
    pub terminal: bool,
}

pub struct Engine {
    b: Backends,
    next_id: u32,
    seen: VecDeque<Seen>,
    /// The newest frame handed out, to tell whether acting changed anything.
    shown: Option<(Target, Vec<u8>)>,
    arbiter: InputArbiter,
    watching: bool,
    settle: (Duration, Duration),
    /// Keys and buttons let go since [`Engine::take_released`].
    released: Vec<String>,
    /// The user allowed real mouse and keyboard input ([`Mode::Drive`]).
    pub real_input: bool,
    /// The check for dangerous lines (Freefall's safety gate), on from the
    /// start. `None`: every line runs, for tests of what lies below it.
    pub gate: Option<Guard>,
}

impl Engine {
    pub fn new(b: Backends) -> Engine {
        Engine {
            b,
            next_id: 0,
            seen: VecDeque::new(),
            shown: None,
            arbiter: InputArbiter::new(),
            watching: false,
            settle: (SETTLE_MIN, SETTLE_MAX),
            released: Vec::new(),
            real_input: false,
            gate: Some(Guard::default()),
        }
    }

    /// Change how long to wait for a window to stop changing (tests).
    pub fn set_settle(&mut self, min: Duration, max: Duration) {
        self.settle = (min, max);
    }

    /// Windows a person would call windows, topmost first.
    pub fn windows(&self) -> Vec<WindowInfo> {
        self.b.capture.windows().into_iter().filter(|w| w.listed).collect()
    }

    /// Show a minimized window without bringing it to the front.
    pub fn restore(&mut self, window: i64) -> Result<(), String> {
        let (target, info) = self.find(window)?;
        if info.minimized {
            self.b.capture.restore(target)
        } else {
            Ok(())
        }
    }

    fn find(&self, window: i64) -> Result<(Target, WindowInfo), String> {
        let windows = self.b.capture.windows();
        let info = windows
            .into_iter()
            .find(|w| w.id == window)
            .ok_or_else(|| format!("there is no window {window}; call list_windows"))?;
        let process = info.owner;
        Ok((Target { process, window }, info))
    }

    /// Capture a window and read its elements.
    pub fn observe(&mut self, window: i64) -> Result<Observation, String> {
        let (target, _) = self.find(window)?;
        self.capture_once(target)
    }

    fn grab(&mut self, view: &View) -> Result<Frame, String> {
        let frame = self.b.capture.grab(view)?;
        privacy::check_frame(view.target, frame.owner, self.b.probe.as_ref())?;
        Ok(frame)
    }

    /// Live layout first, then the frame, then the elements in its pixels.
    fn capture_once(&mut self, target: Target) -> Result<Observation, String> {
        let windows = self.b.capture.windows();
        let view = privacy::view(target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        let frame = self.grab(&view)?;
        let size = [frame.width, frame.height];
        let info = windows
            .iter()
            .find(|w| w.id == target.window)
            .ok_or("the window is closed")?;
        // A window without readable elements can still be worked by pixels.
        let (table, note) = match self.b.ax.tree(&view, size) {
            Ok(tree) => (Table::build(&tree, &view, size), None),
            Err(e) => (
                Table::default(),
                Some(format!("the elements could not be read ({e}); use the image")),
            ),
        };
        self.next_id += 1;
        let observation = Observation {
            id: self.next_id,
            window: target.window,
            app: info.app.clone(),
            title: info.title.clone(),
            jpeg: frame.jpeg,
            width: frame.width,
            height: frame.height,
            elements: table.elements.clone(),
            password_fields: table.secure.len(),
            note,
        };
        self.shown = Some((target, observation.jpeg.clone()));
        self.seen.push_back(Seen {
            id: self.next_id,
            target,
            map: Mapping {
                region: view.region,
                frame: size,
            },
            rect: info.rect,
            table,
        });
        while self.seen.len() > KEEP_OBSERVATIONS {
            self.seen.pop_front();
        }
        Ok(observation)
    }

    /// The window as it looks now, without a new observation: the last one
    /// stays the one to act on.
    pub fn frame(&mut self, window: i64) -> Result<Frame, String> {
        let (target, _) = self.find(window)?;
        let windows = self.b.capture.windows();
        let view = privacy::view(target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        self.grab(&view)
    }

    /// A part of an observation at full resolution: `[x, y, w, h]` in pixels
    /// of its image. For reading only; coordinates stay those of the
    /// observation.
    pub fn zoom(&mut self, observation: u32, rect: [i64; 4]) -> Result<Frame, String> {
        let i = self.index(observation)?;
        let (target, map) = (self.seen[i].target, self.seen[i].map);
        let [fw, fh] = map.frame.map(i64::from);
        let (x1, y1) = (rect[0].clamp(0, fw), rect[1].clamp(0, fh));
        let x2 = rect[0].saturating_add(rect[2]).clamp(0, fw);
        let y2 = rect[1].saturating_add(rect[3]).clamp(0, fh);
        if x2 <= x1 || y2 <= y1 {
            return Err("the region is outside the image".into());
        }
        self.same_place(i)?;
        let windows = self.b.capture.windows();
        let view = privacy::view(target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        let (sx, sy) = (map.region[2] / fw as f64, map.region[3] / fh as f64);
        let region = [
            map.region[0] + x1 as f64 * sx,
            map.region[1] + y1 as f64 * sy,
            (x2 - x1) as f64 * sx,
            (y2 - y1) as f64 * sy,
        ];
        self.grab(&View { region, ..view })
    }

    /// Run a batch of lines. `Err` means nothing was run.
    pub fn act(&mut self, req: &ActRequest, approve: &mut Approver) -> Result<ActReport, String> {
        let parsed = parse_all(req.lines)?;
        let batch = self.begin(req.observation, req.purpose, req.mode, req.cancel, approve)?;
        let mut results = Vec::new();
        for (text, line) in req.lines.iter().zip(&parsed) {
            let outcome = self.run(&batch, line, approve);
            let failed = outcome.is_err();
            results.push(LineResult {
                line: text.trim().to_string(),
                outcome,
            });
            if failed {
                break;
            }
        }
        // Stopped: look once, without waiting for the window to settle.
        let stopped = req.cancel.load(Ordering::SeqCst) || self.arbiter.kill.stopped();
        let after = if stopped {
            self.capture_once(batch.target)
        } else {
            self.settled(&batch)
        };
        Ok(ActReport {
            skipped: parsed.len() - results.len(),
            results,
            after,
        })
    }

    /// Get ready to run lines written against an observation, which has to
    /// be the latest one of its window: older ones show what is gone.
    pub fn begin<'a>(
        &mut self,
        observation: u32,
        purpose: &'a str,
        mode: Mode,
        cancel: &'a AtomicBool,
        approve: &mut Approver,
    ) -> Result<Batch<'a>, String> {
        let target = self.seen[self.index(observation)?].target;
        if let Some(latest) = self.seen.iter().rev().find(|s| s.target == target)
            && latest.id != observation
        {
            return Err(format!(
                "observation {observation} is out of date; the latest one of this window is {}",
                latest.id
            ));
        }
        let (now, info) = self.find(target.window)?;
        if now != target {
            return Err("the window now belongs to another app; call list_windows".into());
        }
        if mode == Mode::Drive && !self.real_input {
            return Err(REAL_INPUT_OFF.into());
        }
        let batch = Batch {
            observation,
            target,
            mode,
            purpose,
            cancel,
            window: match info.title.as_str() {
                "" => info.app.clone(),
                title => format!("{} - {title}", info.app),
            },
            terminal: info.terminal,
        };
        if let Some(gate) = &mut self.gate {
            gate.enter(&batch, &info, approve)?;
        }
        self.watch(mode)?;
        // What the user did before this batch is no takeover of it.
        self.poll_user(cancel, false)?;
        if mode == Mode::Drive {
            self.b.input.activate(target)?;
        }
        Ok(batch)
    }

    fn index(&self, observation: u32) -> Result<usize, String> {
        self.seen
            .iter()
            .position(|s| s.id == observation)
            .ok_or_else(|| format!("no_frame_mapping: there is no observation {observation}; observe first"))
    }

    /// Run one line. A failure lets go of everything the agent holds.
    pub fn run(&mut self, batch: &Batch, line: &Line, approve: &mut Approver) -> Result<String, String> {
        let outcome = self.execute(batch, line, approve);
        if outcome.is_err() && batch.mode != Mode::DryRun {
            self.release_input();
        }
        outcome
    }

    fn execute(&mut self, batch: &Batch, line: &Line, approve: &mut Approver) -> Result<String, String> {
        self.poll_user(batch.cancel, batch.mode == Mode::Drive)?;
        if let Line::Wait { ms } = line {
            return self.wait(*ms, batch);
        }
        let i = self.index(batch.observation)?;
        let what = match line.element() {
            Some(n) => {
                let table = &self.seen[i].table;
                let el = table.get(n).ok_or_else(|| {
                    let count = table.elements.len();
                    format!("stale_target: there is no element #{n}; the observation has {count}")
                })?;
                el.describe()
            }
            None => String::new(),
        };
        if let Some(gate) = &self.gate {
            let held = self.b.input.held();
            if let Some(instead) = gate.check(batch, &self.seen[i].table, line, &held, approve)? {
                return Ok(instead);
            }
            // The user may have taken a while, or pressed Esc twice meanwhile.
            self.poll_user(batch.cancel, false)?;
        }
        let how = match line.element() {
            Some(n) => self.run_element(batch, i, line, n)?,
            None => self.run_raw(batch, i, line)?,
        };
        if let Some(gate) = &mut self.gate {
            gate.ran(batch.target, &self.seen[i].table, line);
        }
        Ok(if what.is_empty() {
            how.to_string()
        } else {
            format!("{how}: {what}")
        })
    }

    fn wait(&mut self, ms: u64, batch: &Batch) -> Result<String, String> {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(format!("waited {ms} ms"));
            }
            std::thread::sleep(left.min(WAIT_SLICE));
            self.poll_user(batch.cancel, batch.mode == Mode::Drive)?;
        }
    }

    /// Pixels only mean something while the window is where it was.
    fn same_place(&self, i: usize) -> Result<(), String> {
        let (_, now) = self.find(self.seen[i].target.window)?;
        if now.rect != self.seen[i].rect {
            return Err(
                "stale_target: the window moved or changed size since the observation; observe it again".into(),
            );
        }
        Ok(())
    }

    /// A line that goes out as mouse and keyboard events.
    fn run_raw(&mut self, batch: &Batch, i: usize, line: &Line) -> Result<&'static str, String> {
        let dry = batch.mode == Mode::DryRun;
        if matches!(line, Line::Release { key } if key == "all") {
            if dry {
                return Ok("dry run");
            }
            self.b.input.release_all()?;
            return Ok("released");
        }
        if line.point().is_some() {
            self.same_place(i)?;
        }
        let events = plan::plan(line, &self.seen[i].map)?;
        if dry {
            return Ok("dry run");
        }
        self.b.input.post(&events, batch.mode, batch.target)
    }

    /// A line on a numbered element, done without the pointer.
    fn run_element(&mut self, batch: &Batch, i: usize, line: &Line, n: u32) -> Result<&'static str, String> {
        let seen = &self.seen[i];
        let el = seen.table.get(n).ok_or("stale_target")?.clone();
        let (frame, rect, mut region) = (seen.map.frame, seen.rect, seen.map.region);
        // Read again: the same element has to be in the same place in the
        // window (which itself may have moved).
        let windows = self.b.capture.windows();
        let now = windows
            .iter()
            .find(|w| w.id == batch.target.window)
            .ok_or("the window is closed")?;
        region[0] += now.rect[0] - rect[0];
        region[1] += now.rect[1] - rect[1];
        let view = privacy::view(batch.target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        let view = View { region, ..view };
        let tree = self.b.ax.tree(&view, frame)?;
        let current = Table::build(&tree, &view, frame)
            .elements
            .into_iter()
            .find(|e| same_element(e, &el))
            .ok_or("stale_target: the element is gone or has moved; observe the window again")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            Line::SetElement { text, .. } => AxAction::Replace(text.clone()),
            _ => return Err("bad_command: not an element command".into()),
        };
        if !current.enabled && action != AxAction::Focus {
            return Err("element_disabled: the element is disabled".into());
        }
        if batch.mode == Mode::DryRun {
            return Ok("dry run");
        }
        self.b.ax.act(&current, &action, batch.mode == Mode::Drive)
    }

    /// The window once it reacted and stopped changing, or after the longest
    /// wait.
    pub fn settled(&mut self, batch: &Batch) -> Result<Observation, String> {
        let target = batch.target;
        if batch.mode == Mode::DryRun {
            return self.capture_once(target);
        }
        let before = self.shown.take().filter(|(t, _)| *t == target).map(|(_, jpeg)| jpeg);
        let (min, max) = self.settle;
        let start = Instant::now();
        std::thread::sleep(min);
        let mut last: Option<Vec<u8>> = None;
        while start.elapsed() < max {
            let windows = self.b.capture.windows();
            let Ok(view) = privacy::view(target, &windows, self.b.capture.screen()) else {
                break;
            };
            let Ok(frame) = self.b.capture.grab(&view) else {
                break;
            };
            if last.as_ref() == Some(&frame.jpeg) && before.as_ref() != Some(&frame.jpeg) {
                break;
            }
            last = Some(frame.jpeg);
            std::thread::sleep(SETTLE_STEP.min(max));
        }
        self.capture_once(target)
    }

    /// Let go of every key and button the agent holds, as a stop does: a held
    /// mouse button goes back to where it went down first.
    pub fn release_input(&mut self) {
        self.released.extend(self.b.input.let_go().unwrap_or_default());
    }

    /// What was let go of since the last call, by a stop or a failed line.
    pub fn take_released(&mut self) -> Vec<String> {
        std::mem::take(&mut self.released)
    }

    /// Keys and buttons the agent holds down now.
    pub fn held(&self) -> Vec<String> {
        self.b.input.held()
    }

    /// Watch for Esc twice (always) and for the user taking over (drive).
    fn watch(&mut self, mode: Mode) -> Result<(), String> {
        if mode == Mode::DryRun || self.watching {
            return Ok(());
        }
        // As in Freefall's client: what cannot be stopped does not run.
        self.b
            .user
            .start()
            .map_err(|e| format!("the Esc monitor cannot start, and without this stop nothing is run: {e}"))?;
        self.watching = true;
        Ok(())
    }

    /// Stop when asked to: from outside, by Esc twice, or (while the agent is
    /// `busy` with the real mouse and keyboard) because the user took them.
    pub fn poll_user(&mut self, cancel: &AtomicBool, busy: bool) -> Result<(), String> {
        let (mut interrupted, mut killed) = (false, false);
        if self.watching {
            for e in self.b.user.drain() {
                match self.arbiter.observe(e, busy) {
                    Decision::Interrupt => interrupted = true,
                    Decision::KillAll => killed = true,
                    Decision::Ignore => {}
                }
            }
        }
        // As Freefall's `on_user_event`: let go at once, whether or not a
        // batch is running to notice.
        if interrupted || killed {
            self.release_input();
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        // Over a mouse move: Esc twice stops everything until `resume`.
        if self.arbiter.kill.stopped() {
            return Err(
                "stopped: the user pressed Esc twice. Ask them before going on; only when they agree, call resume"
                    .into(),
            );
        }
        if interrupted {
            return Err("interrupted: the user is using the mouse or keyboard".into());
        }
        Ok(())
    }

    /// The user agreed to go on after Esc twice.
    pub fn resume(&mut self) {
        if self.watching {
            self.b.user.drain();
        }
        self.arbiter.kill.reset();
    }

    /// Nothing was asked for a while: stop watching and capturing. Without
    /// the monitor Esc twice cannot be seen, so nothing stays held.
    pub fn idle(&mut self) {
        if self.watching {
            self.release_input();
            self.b.user.stop();
            self.watching = false;
        }
        self.b.capture.release();
    }
}

impl Drop for Engine {
    /// An exit, an error or a panic never leaves a key or button down.
    fn drop(&mut self) {
        self.release_input();
    }
}

/// Parse every line before any runs, so a typo in the last one does not
/// leave the first ones half done.
fn parse_all(lines: &[String]) -> Result<Vec<Line>, String> {
    if lines.is_empty() {
        return Err("no commands".into());
    }
    if lines.len() > MAX_LINES {
        return Err(format!("at most {MAX_LINES} commands at a time"));
    }
    let parse = |(i, l): (usize, &String)| {
        lines::parse(l).map_err(|e| format!("command {} ({}): {e}; nothing was run", i + 1, quote(l.trim(), 80)))
    };
    lines.iter().enumerate().map(parse).collect()
}

/// The same element after a fresh read: role, names and place.
fn same_element(a: &AxElement, b: &AxElement) -> bool {
    let near = |a: i64, b: i64| (a - b).abs() <= 2;
    a.role == b.role
        && (&a.title, &a.label, &a.id) == (&b.title, &b.label, &b.id)
        && near(a.x, b.x)
        && near(a.y, b.y)
        && near(a.w, b.w)
        && near(a.h, b.h)
}
