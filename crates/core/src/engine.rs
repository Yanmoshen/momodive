//! The engine: look at a window, run lines in it.
//!
//! Every front end goes through here. [`Engine::observe`] captures one window
//! and reads its elements. [`Engine::act`] runs a batch of lines against an
//! observation: each line is checked by the safety gate, asked about when it
//! has to be, then run; the first one that fails stops the batch.
//!
//! The engine lives on one thread (the OS backends are bound to it); see
//! [`crate::worker`].

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::{AxAction, Backends};
use crate::gate::{self, Context, Landing, Verdict};
use crate::lines::{self, Line};
use crate::plan::{self, Mapping};
use crate::privacy::{self, Process, Table, Target, View, WindowInfo};
use crate::safety::{Decision, InputArbiter};
use crate::types::{AxElement, Mode, quote};

/// Observations that can still be acted on.
const KEEP_OBSERVATIONS: usize = 16;
/// Lines in one batch.
pub const MAX_LINES: usize = 20;
/// After acting, wait for the window to stop changing: at least this long,
pub const SETTLE_MIN: Duration = Duration::from_millis(200);
/// looking again this often,
const SETTLE_STEP: Duration = Duration::from_millis(150);
/// and no longer than this.
pub const SETTLE_MAX: Duration = Duration::from_millis(1500);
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
    /// What the lines are for, in one sentence. Shown to the user when
    /// something has to be confirmed.
    pub purpose: &'a str,
    pub mode: Mode,
    /// Set from outside to stop the batch.
    pub cancel: &'a AtomicBool,
}

/// A question for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    /// The window, as the user knows it: `notepad - notes.txt`.
    pub window: String,
    /// What is about to happen: the line and what it lands on.
    pub action: String,
    pub reason: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// There is no way to ask the user here. Never taken as a yes.
    Unavailable,
}

pub type Approver<'a> = dyn FnMut(&Ask) -> Answer + 'a;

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

/// What has keyboard focus in a window, as far as the lines tell.
struct Focus {
    target: Target,
    element: Option<AxElement>,
    password: bool,
}

pub struct Engine {
    b: Backends,
    next_id: u32,
    seen: VecDeque<Seen>,
    focus: Option<Focus>,
    /// Where the last pointer line went, in pixels of its observation.
    pointer: Option<(i64, i64)>,
    arbiter: InputArbiter,
    watching: bool,
    /// Apps the user allowed real input in.
    drive_allowed: HashSet<Process>,
    /// Apps hosting the agent that the user allowed it to act in.
    host_allowed: HashSet<Process>,
    settle: (Duration, Duration),
}

/// What every line of one batch shares.
struct Batch<'a> {
    req: &'a ActRequest<'a>,
    target: Target,
    window: String,
    terminal: bool,
}

impl Batch<'_> {
    fn ask(&self, action: impl Into<String>, reason: impl Into<String>) -> Ask {
        Ask {
            window: self.window.clone(),
            action: action.into(),
            reason: reason.into(),
            purpose: self.req.purpose.to_string(),
        }
    }
}

impl Engine {
    pub fn new(b: Backends) -> Engine {
        Engine {
            b,
            next_id: 0,
            seen: VecDeque::new(),
            focus: None,
            pointer: None,
            arbiter: InputArbiter::new(),
            watching: false,
            drive_allowed: HashSet::new(),
            host_allowed: HashSet::new(),
            settle: (SETTLE_MIN, SETTLE_MAX),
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
        let info = self
            .b
            .capture
            .windows()
            .into_iter()
            .find(|w| w.id == window)
            .ok_or_else(|| format!("there is no window {window}; call list_windows"))?;
        let target = Target {
            process: info.owner,
            window,
        };
        Ok((target, info))
    }

    /// Capture a window and read its elements.
    pub fn observe(&mut self, window: i64) -> Result<Observation, String> {
        let (target, _) = self.find(window)?;
        self.look(target)
    }

    fn look(&mut self, target: Target) -> Result<Observation, String> {
        let windows = self.b.capture.windows();
        let view = privacy::view(target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        let frame = self.b.capture.grab(&view)?;
        privacy::check_frame(target, frame.owner, self.b.probe.as_ref())?;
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

    /// Run a batch of lines. `Err` means nothing was run.
    pub fn act(&mut self, req: &ActRequest, approve: &mut Approver) -> Result<ActReport, String> {
        let parsed = parse_all(req.lines)?;
        let target = self.current(req.observation)?;
        let (now, info) = self.find(target.window)?;
        if now != target {
            return Err("the window now belongs to another app; call list_windows".into());
        }
        let batch = Batch {
            req,
            target,
            window: match info.title.as_str() {
                "" => info.app.clone(),
                title => format!("{} - {title}", info.app),
            },
            terminal: info.terminal,
        };
        self.permissions(&batch, &info, approve)?;
        self.watch(req.mode)?;
        if req.mode == Mode::Drive {
            self.b.input.activate(target)?;
        }
        let mut results = Vec::new();
        for (text, line) in req.lines.iter().zip(&parsed) {
            let outcome = self.run(&batch, line, approve);
            let failed = outcome.is_err();
            results.push(LineResult {
                line: text.trim().to_string(),
                outcome,
            });
            if failed {
                if req.mode != Mode::DryRun {
                    let _ = self.b.input.let_go();
                }
                break;
            }
        }
        let after = if req.mode == Mode::DryRun {
            self.look(target)
        } else {
            self.settled(target)
        };
        Ok(ActReport {
            skipped: parsed.len() - results.len(),
            results,
            after,
        })
    }

    /// The target of an observation, which has to be the latest one of its
    /// window: older ones show what is no longer there.
    fn current(&self, observation: u32) -> Result<Target, String> {
        let target = self
            .seen
            .iter()
            .find(|s| s.id == observation)
            .map(|s| s.target)
            .ok_or_else(|| format!("there is no observation {observation}; call observe first"))?;
        match self.seen.iter().rev().find(|s| s.target == target) {
            Some(latest) if latest.id != observation => Err(format!(
                "observation {observation} is out of date; the latest one of this window is {}",
                latest.id
            )),
            _ => Ok(target),
        }
    }

    /// What has to be allowed once before anything runs in a window.
    fn permissions(&mut self, batch: &Batch, info: &WindowInfo, approve: &mut Approver) -> Result<(), String> {
        let process = batch.target.process;
        if self.arbiter.kill.stopped() {
            permit(
                approve,
                &batch.ask("continue working", "you stopped momodive by pressing Esc twice"),
            )?;
            self.arbiter.kill.reset();
        }
        if info.hosts_agent && !self.host_allowed.contains(&process) {
            permit(
                approve,
                &batch.ask(
                    "work in this window",
                    "the agent itself runs in this app, so it could answer its own permission prompts there",
                ),
            )?;
            self.host_allowed.insert(process);
        }
        if batch.req.mode == Mode::Drive && !self.drive_allowed.contains(&process) {
            permit(
                approve,
                &batch.ask(
                    "use your real mouse and keyboard in this app until the session ends",
                    "it brings the window to the front and moves your pointer",
                ),
            )?;
            self.drive_allowed.insert(process);
        }
        Ok(())
    }

    /// One line: was it stopped? where does it land? may it run? run it.
    fn run(&mut self, batch: &Batch, line: &Line, approve: &mut Approver) -> Result<String, String> {
        let mode = batch.req.mode;
        self.check_stop(batch.req)?;
        if let Line::Wait { ms } = line {
            return self.wait(*ms, batch.req);
        }
        let i = self
            .seen
            .iter()
            .position(|s| s.id == batch.req.observation)
            .ok_or("the observation is gone")?;
        let held = self.b.input.held();
        let (verdict, what) = {
            let on = self.landing(&self.seen[i], line)?;
            let ctx = Context {
                purpose: batch.req.purpose,
                held: &held,
                drive: mode == Mode::Drive,
                terminal: batch.terminal,
            };
            let what = on.elements.first().map(|e| e.describe()).unwrap_or_default();
            (gate::check(line, &on, &ctx), what)
        };
        match verdict {
            Verdict::Allow => {}
            Verdict::Deny(why) => return Err(format!("refused: {why}")),
            // A dry run posts nothing, so there is nothing to agree to.
            Verdict::Confirm(why) if mode == Mode::DryRun => return Ok(format!("dry run, would ask first: {why}")),
            Verdict::Confirm(why) => {
                permit(approve, &batch.ask(action_text(line, &what), why))?;
                // The user may have taken a while, or pressed Esc twice meanwhile.
                self.check_stop(batch.req)?;
            }
        }
        let how = match line.element() {
            Some(n) => self.run_element(mode, batch.target, i, line, n)?,
            None => self.run_raw(mode, batch.target, i, line)?,
        };
        self.remember(batch.target, i, line);
        Ok(if what.is_empty() {
            how.to_string()
        } else {
            format!("{how}: {what}")
        })
    }

    fn wait(&mut self, ms: u64, req: &ActRequest) -> Result<String, String> {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(format!("waited {ms} ms"));
            }
            std::thread::sleep(left.min(WAIT_SLICE));
            self.check_stop(req)?;
        }
    }

    /// What the line lands on in the observation.
    fn landing<'a>(&'a self, seen: &'a Seen, line: &Line) -> Result<Landing<'a>, String> {
        let mut on = Landing::default();
        if let Some(n) = line.element() {
            let count = seen.table.elements.len();
            let el = seen
                .table
                .get(n)
                .ok_or_else(|| format!("there is no element #{n}; the observation has {count}"))?;
            on.elements.push(el);
            return Ok(on);
        }
        let points: Vec<(i64, i64)> = match line {
            Line::Drag { x1, y1, x2, y2 } => vec![(*x2, *y2), (*x1, *y1)],
            // A button fires where the pointer is.
            Line::Hold { key } | Line::Release { key } if key.starts_with("mouse") || key == "all" => {
                self.pointer.into_iter().collect()
            }
            Line::Click { .. } | Line::Double { .. } | Line::Move { .. } | Line::Scroll { .. } => {
                line.point().into_iter().collect()
            }
            _ => {
                if let Some(f) = self.focus.as_ref().filter(|f| f.target == seen.target) {
                    on.focused = true;
                    on.password = f.password;
                    on.elements.extend(&f.element);
                } else {
                    // Nothing says where the keys go. With a password field
                    // on screen they may well go there.
                    on.password = matches!(line, Line::Type { .. }) && !seen.table.secure.is_empty();
                }
                return Ok(on);
            }
        };
        for (x, y) in points {
            on.password |= seen.table.password_at(x, y);
            on.elements.extend(seen.table.at(x, y));
        }
        Ok(on)
    }

    /// A line that goes out as mouse and keyboard events.
    fn run_raw(&mut self, mode: Mode, target: Target, i: usize, line: &Line) -> Result<&'static str, String> {
        if matches!(line, Line::Release { key } if key == "all") {
            if mode == Mode::DryRun {
                return Ok("dry run");
            }
            self.b.input.release_all()?;
            return Ok("released");
        }
        if line.point().is_some() {
            let (_, now) = self.find(target.window)?;
            if now.rect != self.seen[i].rect {
                return Err("the window moved or changed size since the observation; observe it again".into());
            }
        }
        let events = plan::plan(line, &self.seen[i].map)?;
        if mode == Mode::DryRun {
            return Ok("dry run");
        }
        let posted = self.b.input.post(&events, mode, target);
        if posted.is_err() {
            // Part of it may have gone out.
            let _ = self.b.input.let_go();
        }
        posted
    }

    /// A line on a numbered element, done without the pointer.
    fn run_element(
        &mut self,
        mode: Mode,
        target: Target,
        i: usize,
        line: &Line,
        n: u32,
    ) -> Result<&'static str, String> {
        let seen = &self.seen[i];
        let el = seen.table.get(n).ok_or("no such element")?.clone();
        let (frame, rect, mut region) = (seen.map.frame, seen.rect, seen.map.region);
        // Read again: the same element has to be in the same place in the
        // window (which itself may have moved).
        let windows = self.b.capture.windows();
        let now = windows
            .iter()
            .find(|w| w.id == target.window)
            .ok_or("the window is closed")?;
        region[0] += now.rect[0] - rect[0];
        region[1] += now.rect[1] - rect[1];
        let view = privacy::view(target, &windows, self.b.capture.screen()).map_err(|r| r.message())?;
        let view = View { region, ..view };
        let tree = self.b.ax.tree(&view, frame)?;
        let current = Table::build(&tree, &view, frame)
            .elements
            .into_iter()
            .find(|e| same_element(e, &el))
            .ok_or("the element is gone or has moved; observe the window again")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            Line::SetElement { text, .. } => AxAction::Replace(text.clone()),
            _ => return Err("not an element command".into()),
        };
        if !current.enabled && action != AxAction::Focus {
            return Err("the element is disabled".into());
        }
        if mode == Mode::DryRun {
            return Ok("dry run");
        }
        self.b.ax.act(&current, &action, mode == Mode::Drive)
    }

    /// Keep track of the pointer and the keyboard focus after a line that ran.
    fn remember(&mut self, target: Target, i: usize, line: &Line) {
        let to = match line {
            Line::Drag { x2, y2, .. } => Some((*x2, *y2)),
            _ => line.point(),
        };
        if to.is_some() {
            self.pointer = to;
        }
        let table = &self.seen[i].table;
        let (element, password) = match line {
            Line::Click { x, y, .. } | Line::Double { x, y } => (
                table.at(*x, *y).first().map(|e| (*e).clone()),
                table.password_at(*x, *y),
            ),
            Line::TypeElement { n, .. } | Line::SetElement { n, .. } | Line::FocusElement { n } => {
                (table.get(*n).cloned(), false)
            }
            // Tab moves the focus somewhere the lines do not say.
            Line::Press { keys } if keys.iter().any(|k| k == "tab") => {
                self.focus = None;
                return;
            }
            _ => return,
        };
        self.focus = Some(Focus {
            target,
            element,
            password,
        });
    }

    /// The window once it stopped changing, or after the longest wait.
    fn settled(&mut self, target: Target) -> Result<Observation, String> {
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
            if last.as_ref() == Some(&frame.jpeg) {
                break;
            }
            last = Some(frame.jpeg);
            std::thread::sleep(SETTLE_STEP.min(max));
        }
        self.look(target)
    }

    /// Watch for Esc twice (always) and for the user taking over (drive).
    fn watch(&mut self, mode: Mode) -> Result<(), String> {
        if mode == Mode::DryRun || self.watching {
            return Ok(());
        }
        match self.b.user.start() {
            Ok(()) => self.watching = true,
            // Without it the user could not stop real input.
            Err(e) if mode == Mode::Drive => return Err(format!("real input needs the Esc monitor: {e}")),
            Err(_) => {}
        }
        Ok(())
    }

    /// Stop when asked to: from outside, by Esc twice, or because the user
    /// touched the mouse or keyboard the agent is using.
    fn check_stop(&mut self, req: &ActRequest) -> Result<(), String> {
        if req.cancel.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        if !self.watching {
            return Ok(());
        }
        // The strongest decision counts: Esc twice over a mouse move.
        let mut interrupted = false;
        for e in self.b.user.drain() {
            match self.arbiter.observe(e, req.mode == Mode::Drive) {
                Decision::Ignore => {}
                Decision::Interrupt => interrupted = true,
                Decision::KillAll => {
                    return Err("stopped: the user pressed Esc twice; ask them before going on".into());
                }
            }
        }
        if interrupted {
            return Err("stopped: the user is using the mouse or keyboard".into());
        }
        Ok(())
    }

    /// Nothing was asked for a while: stop watching and capturing.
    pub fn idle(&mut self) {
        if self.watching {
            self.b.user.stop();
            self.watching = false;
        }
        self.b.capture.release();
    }

    /// Let go of everything and forget every observation and permission.
    pub fn reset(&mut self) {
        let _ = self.b.input.let_go();
        self.idle();
        self.seen.clear();
        self.focus = None;
        self.pointer = None;
        self.drive_allowed.clear();
        self.host_allowed.clear();
    }
}

impl Drop for Engine {
    /// An exit, an error or a panic never leaves a key or button down.
    fn drop(&mut self) {
        let _ = self.b.input.let_go();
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
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            lines::parse(l).map_err(|e| format!("command {} ({}): {e}; nothing was run", i + 1, quote(l.trim(), 80)))
        })
        .collect()
}

fn permit(approve: &mut Approver, ask: &Ask) -> Result<(), String> {
    match approve(ask) {
        Answer::Yes => Ok(()),
        Answer::No => Err(format!("the user said no ({})", ask.reason)),
        Answer::Unavailable => Err(format!(
            "this needs the user's permission ({}), and this client cannot ask them; leave this step to the user",
            ask.reason
        )),
    }
}

/// The line as the user reads it in a question: `press button "Send"`.
fn action_text(line: &Line, what: &str) -> String {
    let on = |verb: &str| match what {
        "" => format!("{verb} a spot in the window"),
        what => format!("{verb} {what}"),
    };
    match line {
        Line::PressElement { .. } => on("press"),
        Line::Click { .. } => on("click"),
        Line::Double { .. } => on("double-click"),
        Line::Drag { .. } => on("drag to"),
        Line::TypeElement { text, .. } | Line::Type { text } => format!("{}: {}", on("type into"), shown(text)),
        Line::SetElement { text, .. } => format!("{}: {}", on("fill in"), shown(text)),
        Line::Press { keys } => format!("press {}", gate::key_names(keys)),
        Line::Hold { key } => format!("hold {key}"),
        Line::Release { key } => format!("release {key}"),
        _ => on("act on"),
    }
}

fn shown(text: &str) -> String {
    quote(&text.replace('\n', " ⏎ "), 200)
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
