//! The planner: give it a task and it works until the task is done. The same
//! loop runs behind every front end.
//!
//! Each turn the model gets the newest screenshot, the element list and what
//! happened so far, and writes command lines. Every line runs as soon as it
//! is complete, while the model keeps writing. Then the window settles and the
//! next turn starts, until the model says `done` and the decider agrees.
//!
//! Translated from Freefall's `brain/loop.py` (`run`, `_turn`, `_dispatch`,
//! the repeat guard, the drawing limits, `_settle`, `_early_done`,
//! `_verify_done`), with the refusal rules of `server/dispatch.py`. Lines are
//! parsed by Freefall's own parser (`momodive_lines`) and checked by
//! [`guard::StreamGuard`]; the engine runs them one at a time.
//!
//! Not here, because momodive has nothing for them yet: the mid-turn replan
//! check (it needs a stream of frames), the pointer lane, drawing on the
//! screen, `open`, voice and Guide mode. The model's reply comes from a
//! thread of its own, so a stop by the user never waits for the network.

pub mod dispatch;
pub mod guard;
pub mod prompt;
pub mod tasks;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use momodive_lines::commands::{Command, LineParser, NORM1000, PIXELS, Parsed};
use momodive_pycompat::text::{prefix, repr};
use serde_json::Value;

use crate::engine::{Batch, Engine, Observation};
use crate::gate::guard::{Answer, Ask};
use crate::lines::Line;
use crate::model::config::{Config, Role};
use crate::model::decide::{self, Decider};
use crate::model::openai_compatible::OpenAiCompatible;
use crate::model::{Http, Message, Provider, Request, Space};
use crate::types::Mode;

use dispatch::{MAX_RECOVERIES, Step, TaskOp};
use guard::{Delta, StreamGuard};
use prompt::{MAX_STROKE_POINTS, MAX_STROKES_PER_TURN};
use tasks::TaskList;

/// Turns, when the user has not set a limit. Real input gets more.
const MAX_TURNS: u32 = 6;
const DRIVE_MAX_TURNS: u32 = 10;
/// For the whole task.
const MAX_TIME: Duration = Duration::from_secs(120);
/// step_done below this: keep going, or report unverified.
const DONE_THRESHOLD: f64 = 0.5;
/// After a turn that acted but did not say done, step_done about the whole
/// task while the next planner turn starts; from here on the task ends.
const EARLY_DONE_THRESHOLD: f64 = 0.8;
/// A decider answer later than this counts as none.
const DECIDE_TIMEOUT: Duration = Duration::from_secs(8);
/// After the user took over: go on once they leave it alone this long.
const USER_IDLE: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(50);

/// The models a task needs.
#[derive(Clone)]
pub struct Models {
    pub planner: Arc<dyn Provider>,
    pub max_tokens: u32,
    /// Judges whether the task is done.
    pub decider: Decider,
}

impl Models {
    pub fn new(config: &Config, http: &Arc<dyn Http>) -> Result<Models, String> {
        let planner = config.model(Role::Planner)?.ok_or_else(no_planner)?;
        Ok(Models {
            max_tokens: planner.max_tokens,
            planner: Arc::new(OpenAiCompatible::new(planner, http.clone())),
            decider: decider(config, http)?,
        })
    }
}

/// The model that answers questions: the decider, or the planner when the user
/// has not set one.
pub fn decider(config: &Config, http: &Arc<dyn Http>) -> Result<Decider, String> {
    let model = match config.model(Role::Decider)? {
        Some(model) => model,
        None => config.model(Role::Planner)?.ok_or_else(no_planner)?,
    };
    Ok(Decider::new(Arc::new(OpenAiCompatible::new(model, http.clone()))))
}

/// Says where to set the model. The person reads this, so it is in Chinese
/// first, like the desktop app it points to.
fn no_planner() -> String {
    let file = match Config::path() {
        Some(p) if p.exists() => p.display().to_string(),
        Some(p) => format!("{}（现在还没有这个文件，新建后会用它）", p.display()),
        None => "用环境变量 MOMODIVE_CONFIG 指定".into(),
    };
    format!(
        "还没有设置规划模型。请打开 momodive 桌面程序，在左侧点“模型”，填写服务地址、密钥和模型名。\
         也可以直接编辑设置文件：{file}。\n\
         No planner model is set. Set it on the models page of the desktop app or in that file, or set \
         MOMODIVE_PLANNER_BASE_URL, MOMODIVE_PLANNER_MODEL and MOMODIVE_PLANNER_API_KEY"
    )
}

pub struct Task<'a> {
    pub window: i64,
    pub text: &'a str,
    pub mode: Mode,
    /// Set from outside to stop.
    pub cancel: &'a AtomicBool,
    pub max_turns: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    /// The model asked the user something instead of acting.
    Asked,
    /// It says it is done, but that could not be confirmed.
    Unverified,
    MaxTurns,
    Timeout,
    Stopped,
    /// It kept repeating itself.
    Stuck,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Asked => "asked",
            Status::Unverified => "unverified",
            Status::MaxTurns => "max_turns",
            Status::Timeout => "timeout",
            Status::Stopped => "stopped",
            Status::Stuck => "stuck",
            Status::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: Status,
    /// What the model says it did or asks; for a stop, why.
    pub summary: String,
    pub error: Option<String>,
    /// The decider's probability that the task is done.
    pub verified: Option<f64>,
    pub turns: u32,
    pub commands: usize,
    /// The planner model, when the call to it failed.
    pub failed_model: String,
    /// The window at the end.
    pub after: Option<Observation>,
}

impl Outcome {
    /// What the user sees when a task ends without `done`: the status in
    /// plain words, plus the error when there is one, on one line (Freefall's
    /// `failure_message`).
    pub fn message(&self) -> String {
        let reason = one_line(self.error.as_deref().unwrap_or_default());
        let with = |text: String| {
            if reason.is_empty() {
                text
            } else {
                format!("{text}: {reason}")
            }
        };
        let text = match self.status {
            Status::Error if !self.failed_model.is_empty() => {
                with(format!("Model call failed ({})", self.failed_model))
            }
            Status::Error => with("Task failed".into()),
            Status::MaxTurns => format!(
                "Stopped after {} {} without finishing",
                self.turns,
                if self.turns == 1 { "turn" } else { "turns" }
            ),
            Status::Timeout => "Task exceeded its time limit".into(),
            // The repeated lines can hold text the model typed: never echoed.
            Status::Stuck => "Stopped: the same actions kept repeating without progress".into(),
            Status::Stopped if !self.summary.is_empty() && self.summary != "stopped" => {
                format!("Task stopped: {}", self.summary)
            }
            Status::Stopped => "Task stopped".into(),
            _ => with("Task ended without verification".into()),
        };
        prefix(&text, 300).to_string()
    }

    /// The history note of a task that did not end done. An unverified run
    /// keeps the model's claim, marked so it never reads as a success
    /// (Freefall's `failure_note`).
    pub fn note(&self) -> String {
        if self.status == Status::Unverified && !self.summary.is_empty() {
            return prefix(&format!("Not verified: {}", one_line(&self.summary)), 300).to_string();
        }
        self.message()
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Work on a task until it ends. `progress` gets one line per step. Keys and
/// buttons are released however it ends.
pub fn run(
    engine: &mut Engine,
    models: &Models,
    task: &Task,
    approve: &mut dyn FnMut(&Ask) -> Answer,
    progress: &mut dyn FnMut(&str),
) -> Outcome {
    let mut brain = Brain {
        space: models.planner.space(),
        engine,
        models,
        task,
        approve,
        progress,
        start: Instant::now(),
        confirmed: Vec::new(),
        feedback: Vec::new(),
        said: Vec::new(),
        tasks: TaskList::new(task.text),
        hints: Vec::new(),
        zooms: Vec::new(),
        prev_actions: Vec::new(),
        repeat_streak: 0,
        recoveries: 0,
        interrupted: false,
        out: Outcome {
            status: Status::MaxTurns,
            summary: String::new(),
            error: None,
            verified: None,
            turns: 0,
            commands: 0,
            failed_model: String::new(),
            after: None,
        },
    };
    if let Err(end) = brain.run() {
        let out = &mut brain.out;
        match end {
            End::Stopped(why) => (out.status, out.summary) = (Status::Stopped, why),
            End::Interrupted => (out.status, out.summary) = (Status::Stopped, "interrupted".into()),
            End::Timeout => out.status = Status::Timeout,
            End::Failed(why) => (out.status, out.error) = (Status::Error, Some(why)),
            End::Model(why) => {
                out.status = Status::Error;
                out.error = Some(why);
                out.failed_model = prefix(&brain.models.planner.name(), 80).to_string();
            }
        }
    }
    let Brain { engine, out, .. } = brain;
    engine.release_input();
    out
}

/// Why a task cannot go on.
enum End {
    /// The user stopped it, or a line failed and the task stops (the kill
    /// switch's reason).
    Stopped(String),
    Timeout,
    /// The user took the mouse or keyboard.
    Interrupted,
    Failed(String),
    /// The planner model's call failed.
    Model(String),
}

impl From<String> for End {
    fn from(e: String) -> End {
        if e.starts_with("stopped") {
            End::Stopped(e)
        } else if e.starts_with("interrupted") {
            End::Interrupted
        } else {
            End::Failed(e)
        }
    }
}

enum Reply {
    Text(String),
    End(Result<(), String>),
}

/// What one turn did.
#[derive(Default)]
struct Turn {
    commands: usize,
    /// A line that changes something ran (Freefall's `_turn_mutated`).
    mutated: bool,
    /// A line was refused or failed: no `done` from this turn, and in
    /// Background mode every later line of it is refused too.
    refused: bool,
    /// The rest of the turn is skipped: a refused line, or the user took over.
    interrupted: bool,
    done: Option<String>,
    /// Every verb that came up for dispatch.
    verbs: BTreeSet<String>,
    /// Acting lines as written, and the ones skipped as repeats.
    actions: Vec<String>,
    blocked: Vec<String>,
    /// The last acting line that ran without an error.
    last: Option<Command>,
    /// Mouse strokes, and move points in the current one.
    strokes: u32,
    points: u32,
    /// A line went past the drawing limits.
    capped: bool,
}

impl Turn {
    /// This turn said something and did nothing else: no action, no wait,
    /// no inspecting, no done.
    fn asked(&self) -> bool {
        self.verbs.contains("say") && self.verbs.iter().all(|v| matches!(v.as_str(), "say" | "note" | "task"))
    }
}

struct Brain<'a> {
    engine: &'a mut Engine,
    models: &'a Models,
    task: &'a Task<'a>,
    approve: &'a mut dyn FnMut(&Ask) -> Answer,
    progress: &'a mut dyn FnMut(&str),
    space: Space,
    start: Instant,
    confirmed: Vec<String>,
    feedback: Vec<String>,
    said: Vec<String>,
    tasks: TaskList,
    /// Said to the model every turn.
    hints: Vec<String>,
    /// Regions to show next turn, and what they are.
    zooms: Vec<(Vec<u8>, String)>,
    /// The acting lines of the last turn that had any, and how many turns in
    /// a row repeated them without the window changing.
    prev_actions: Vec<String>,
    repeat_streak: u32,
    /// Refused lines worked around in a row.
    recoveries: u32,
    /// The user took over; dealt with at the start of the next turn.
    interrupted: bool,
    out: Outcome,
}

impl Brain<'_> {
    fn run(&mut self) -> Result<(), End> {
        let mode = self.task.mode;
        let dry = mode == Mode::DryRun;
        let default = if mode == Mode::Drive {
            DRIVE_MAX_TURNS
        } else {
            MAX_TURNS
        };
        let limit = self.task.max_turns.unwrap_or(default).max(1);
        if mode == Mode::Background {
            self.hints.push(prompt::BACKGROUND_HINT.into());
        }
        let mut seen = self.engine.observe(self.task.window)?;
        self.out.after = Some(seen.clone());
        let mut last = Turn::default();
        while self.out.turns < limit {
            self.check()?;
            if std::mem::take(&mut self.interrupted) {
                self.engine.release_input();
                self.note_progress("interrupted: waiting for the user to be idle for 1.5 s");
                self.wait_until_idle()?;
                self.feedback
                    .push("The user interrupted; re-check the screen before acting.".into());
                seen = self.engine.observe(self.task.window)?;
                self.out.after = Some(seen.clone());
            }
            self.out.turns += 1;
            // Overlap: the planner starts on the same frame while step_done
            // judges it; the planner's lines wait for the answer.
            let early = (last.mutated && !last.refused && !last.capped && !dry)
                .then(|| self.judge("everything the task asks for is complete.", &seen));
            let reply = self.ask(limit, &seen);
            if let Some(early) = early
                && let Some(p) = self.verdict(early, "early step_done")?
                && p >= EARLY_DONE_THRESHOLD
            {
                self.out.turns -= 1; // that planner turn was abandoned before it acted
                self.out.status = Status::Done;
                self.out.verified = Some(p);
                self.out.summary = format!("verified complete by step_done (p={p:.2}) without another planner turn");
                break;
            }
            let batch = self
                .engine
                .begin(seen.id, self.task.text, mode, self.task.cancel, &mut *self.approve)?;
            let mut turn = Turn::default();
            match self.turn(&batch, &seen, reply, &mut turn) {
                Ok(()) => {}
                Err(End::Interrupted) => {
                    self.interrupted = true;
                    turn.interrupted = true;
                }
                Err(end) => return Err(end),
            }
            self.out.commands += turn.commands;

            // Let the window react before the next look (Freefall's `_settle`).
            let now = if turn.mutated {
                self.engine.settled(&batch)
            } else {
                self.engine.observe(self.task.window)
            };
            let now = match now {
                Ok(now) => now,
                Err(e) => {
                    // Closing the window may be what the task was.
                    let Some(summary) = turn.done else {
                        return Err(e.into());
                    };
                    self.out.status = Status::Unverified;
                    self.out.summary = summary;
                    self.out.error = Some(format!("the window cannot be seen any more: {e}"));
                    return Ok(());
                }
            };
            let before = std::mem::replace(&mut seen, now);
            self.out.after = Some(seen.clone());
            // Counted for the whole turn: the window is only looked at between turns.
            let moved = before.jpeg != seen.jpeg || before.elements != seen.elements;
            let no_change = !dry && !moved && self.no_change(&turn);

            if turn.done.is_none() && turn.asked() {
                // The model needs the user. Another turn would only ask again
                // on the same screen; the user answers with a new task.
                self.out.status = Status::Asked;
                self.out.summary = self.said.last().cloned().unwrap_or_default();
                break;
            }
            if let Some(summary) = turn.done.take() {
                if no_change {
                    // The done turn's own action changed nothing on screen:
                    // that is not done, whatever the summary says.
                    self.note_progress("done refused: the last action changed nothing on screen");
                    self.feedback.push(
                        "You wrote done, but your last action changed nothing on screen, so it did not take effect. \
                         If the task was already complete before it, reply with done alone; otherwise try another \
                         way."
                            .into(),
                    );
                    if self.after_repeat(&turn, moved) {
                        break;
                    }
                    if self.out.turns < limit {
                        last = turn;
                        continue;
                    }
                    self.out.status = Status::Unverified;
                    self.out.summary = summary;
                    self.out.error =
                        Some("model said done but its last action changed nothing on screen (no turns left)".into());
                    break;
                }
                let p = self.verify_done(&summary, &seen)?;
                self.out.verified = p;
                if !dry && p.is_none() {
                    // The action may have succeeded. A missing verdict is no reason to repeat it.
                    self.out.status = Status::Unverified;
                    self.out.summary = summary;
                    self.out.error = Some("model said done but step_done returned no verdict".into());
                    break;
                }
                if let Some(p) = p
                    && p < DONE_THRESHOLD
                {
                    if !dry && self.after_repeat(&turn, moved) {
                        break;
                    }
                    if !dry && self.out.turns < limit {
                        self.note_progress(&format!(
                            "not done yet: step_done p={p:.2} < {DONE_THRESHOLD}, continuing"
                        ));
                        self.feedback.push(format!(
                            "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and continue."
                        ));
                        last = turn;
                        continue;
                    }
                    let why = if dry {
                        "dry-run: the screen never changes"
                    } else {
                        "no turns left"
                    };
                    self.out.status = Status::Unverified;
                    self.out.summary = summary;
                    self.out.error = Some(format!(
                        "model said done but step_done p={p:.2} < {DONE_THRESHOLD} (the latest screenshot does not \
                         show the claimed effect; {why})"
                    ));
                    break;
                }
                self.out.status = Status::Done;
                self.out.summary = summary;
                break;
            }
            if self.after_repeat(&turn, moved) {
                break;
            }
            last = turn;
        }
        Ok(())
    }

    // ------------------------------------------------------------- one turn

    /// Run the lines of one reply as they arrive.
    fn turn(&mut self, batch: &Batch, seen: &Observation, reply: Receiver<Reply>, turn: &mut Turn) -> Result<(), End> {
        let space = match self.space {
            Space::Pixels => PIXELS,
            Space::Norm1000 => NORM1000,
        };
        let size = |v: u32| Some(i64::from(v));
        let mut parser = LineParser::new(
            size(seen.width),
            size(seen.height),
            space,
            dispatch::elements(seen),
            true,
        )
        .map_err(End::Failed)?;
        let mut guard = StreamGuard::default();
        loop {
            let parsed = match self.next(&reply)? {
                Reply::Text(raw) => {
                    // Each part of the reply once, in order.
                    let chunk = guard.feed(Delta::Text(&raw));
                    if let Some(why) = guard.diverged {
                        self.note_progress(&format!("reply not trusted: {why}; stopping this turn"));
                        self.feedback.push(
                            "Your reply started over with different lines after some had already run. Look at the \
                             new screenshot and plan from there."
                                .into(),
                        );
                        break;
                    }
                    parser.feed(&chunk)
                }
                Reply::End(Ok(())) => {
                    if guard.missing() > 0 {
                        // A gap that was never filled: the lines after it never run.
                        self.note_progress(&format!(
                            "reply incomplete: {} chunk(s) arrived after a gap that never filled",
                            guard.missing()
                        ));
                        self.feedback
                            .push("Part of your reply was lost in transit; the lines after it did not run.".into());
                    } else {
                        let rest = parser.flush();
                        self.handle(batch, seen, rest, turn)?;
                    }
                    break;
                }
                Reply::End(Err(e)) => {
                    self.note_progress(&format!("provider error: {}", prefix(&e, 300)));
                    return Err(End::Model(e));
                }
            };
            self.handle(batch, seen, parsed, turn)?;
            if turn.done.is_some() || turn.interrupted {
                break; // what the model still writes is not read
            }
        }
        if turn.commands == 0 {
            self.feedback
                .push("Your last reply had no valid command lines. Reply with commands only.".into());
            if let Some(prose) = parser.prose.last() {
                let shown = repr(prefix(prose, 160));
                self.note_progress(&format!("model prose (ignored): {shown}"));
            }
        }
        Ok(())
    }

    fn handle(&mut self, batch: &Batch, seen: &Observation, parsed: Vec<Parsed>, turn: &mut Turn) -> Result<(), End> {
        for p in parsed {
            if turn.done.is_some() {
                // `done` ends the turn: lines the model wrote after it never run.
                let raw = match &p {
                    Parsed::Command(c) => &c.raw,
                    Parsed::Rejected(r) => &r.raw,
                };
                self.note_progress(&format!("ignored after done: {raw}"));
                continue;
            }
            match p {
                Parsed::Rejected(r) => {
                    let raw = repr(&r.raw);
                    self.note_progress(&format!("rejected: {raw} ({})", r.reason));
                    self.feedback.push(format!("rejected {raw}: {}", r.reason));
                }
                Parsed::Command(cmd) => {
                    turn.commands += 1;
                    self.note_progress(&format!("cmd {}.{}  {}", self.out.turns, turn.commands, cmd.raw));
                    self.dispatch(batch, seen, cmd, turn)?;
                }
            }
        }
        Ok(())
    }

    /// Check one line and run it (Freefall's `_dispatch`).
    fn dispatch(&mut self, batch: &Batch, seen: &Observation, cmd: Command, turn: &mut Turn) -> Result<(), End> {
        let written = cmd.as_written().to_string();
        if turn.interrupted {
            self.confirmed.push(format!("{written} (skipped: interrupted)"));
            return Ok(());
        }
        turn.verbs.insert(cmd.verb.clone());
        if self.task.mode == Mode::Background && (turn.refused || dispatch::global_shortcut(&cmd)) {
            // Keys reach only the target window: a system shortcut does
            // nothing, and the rest of its turn was planned on it.
            if turn.refused {
                self.confirmed
                    .push(format!("{written} (skipped: an earlier line was refused)"));
            } else {
                turn.refused = true;
                self.confirmed.push(format!("{written} (refused: background mode)"));
                self.feedback.push(format!(
                    "{written} refused: in Background mode keys reach only the window you work in, so system \
                     shortcuts (Start, the app switcher) do nothing. Work inside this window. The rest of that turn \
                     was skipped."
                ));
            }
            return Ok(());
        }
        let step = dispatch::step(&cmd);
        if let Step::Unavailable(why) = step {
            // Nothing was acted on; the run goes on.
            self.confirmed.push(format!("{written} (refused: {why})"));
            self.feedback.push(format!("{written} refused: {why}."));
            return Ok(());
        }
        if let Some(why) = self.stroke_limit(&cmd, turn) {
            // Not a denial: the model finishes the drawing next turn.
            let first = !turn.capped;
            turn.capped = true;
            self.confirmed.push(format!("{written} (skipped: {why})"));
            if first {
                self.feedback.push(format!(
                    "{written} and the rest of that turn were skipped: {why}. One turn draws at most \
                     {MAX_STROKES_PER_TURN} strokes and {MAX_STROKE_POINTS} move points in one stroke; look at the new \
                     screenshot and draw the rest now."
                ));
                self.note_progress(&format!("  SKIPPED {}: {why}", cmd.raw));
            }
            return Ok(());
        }
        if dispatch::mutating(&cmd.verb) && self.repeats(&written, turn) {
            let shown = if matches!(cmd.verb.as_str(), "type" | "el_type") {
                "type [redacted]".to_string()
            } else {
                written.clone()
            };
            turn.blocked.push(shown);
            self.confirmed.push(format!(
                "{written} (skipped: the same action already ran in the last two turns)"
            ));
            self.note_progress(&format!("  SKIPPED {}: repeated", cmd.raw));
            return Ok(());
        }
        match step {
            Step::Run(line) => return self.act(batch, &cmd, line, turn),
            Step::Say(text) => {
                self.note_progress(&format!("say: {}", repr(&text)));
                self.said.push(text);
            }
            Step::Note(text) => {
                let task = self.tasks.active();
                self.tasks.note_for(task, &text);
            }
            Step::Done(text) => turn.done = Some(if text.is_empty() { "done".into() } else { text }),
            Step::Inspect(rect) => self.inspect(seen, rect),
            Step::Task(op) => self.task_cmd(op),
            Step::Unavailable(_) => {}
        }
        self.confirmed.push(format!("{written} (ok)"));
        Ok(())
    }

    /// Send one line to the engine, and decide what a failure means for the
    /// task (`SessionBrain._dispatch` in Freefall's `server/dispatch.py`).
    fn act(&mut self, batch: &Batch, cmd: &Command, line: Line, turn: &mut Turn) -> Result<(), End> {
        let written = cmd.as_written().to_string();
        let mutating = dispatch::mutating(&cmd.verb);
        let e = match self.engine.run(batch, &line, &mut *self.approve) {
            Ok(how) => {
                self.note_progress(&format!("{written} -> {how}"));
                let status = if how.starts_with("dry run") {
                    "ok, simulated"
                } else {
                    "ok"
                };
                self.confirmed.push(format!("{written} ({status})"));
                if mutating {
                    turn.mutated = true;
                    self.recoveries = 0;
                    turn.last = Some(cmd.clone());
                }
                return Ok(());
            }
            Err(e) => e,
        };
        let end = End::from(e.clone());
        if matches!(end, End::Stopped(_) | End::Interrupted) {
            // The stop came before the line went out: it never ran.
            if mutating && turn.actions.last() == Some(&written) {
                turn.actions.pop();
            }
            self.confirmed.push(format!("{written} (skipped: interrupted)"));
            return Err(end);
        }
        self.note_progress(&format!("{written} failed: {e}"));
        // `click 1 2 (denied: dangerous shell text)`, as Freefall's brain
        // records a line its gate stopped.
        if e.starts_with("denied: ") {
            self.confirmed.push(format!("{written} ({e})"));
        } else {
            self.confirmed.push(format!("{written} (error: {e})"));
        }
        self.feedback.push(format!("{written} failed: {e}"));
        turn.mutated |= mutating;
        // A previous line may have worked; its screen cannot verify the
        // refused step. The rest of the turn was planned on this one.
        turn.done = None;
        turn.refused = true;
        turn.interrupted = true;
        let code = dispatch::code(&e);
        if code == "stale_target" {
            return Ok(()); // the next turn looks at the window again
        }
        if let Some(hint) = dispatch::recoverable(&e, self.task.mode)
            && self.recoveries < MAX_RECOVERIES
        {
            // Nothing was sent: tell the planner why and let it try another
            // way on the next turn.
            self.recoveries += 1;
            self.feedback.push(format!("{} did not run ({code}): {hint}", cmd.raw));
            return Ok(());
        }
        self.out.error = Some(format!("{written} failed: {e}"));
        Err(End::Stopped("command failed or denied".into()))
    }

    /// Record an action line; true when it should not run: the last two turns
    /// ran these same actions and this turn is starting a third copy.
    fn repeats(&mut self, written: &str, turn: &mut Turn) -> bool {
        let i = turn.actions.len();
        turn.actions.push(written.to_string());
        self.repeat_streak >= 1 && self.prev_actions.get(..=i) == Some(&turn.actions[..])
    }

    /// After a turn: update the repeat streak, warn on the first repeat. True
    /// when the turn only tried to repeat itself again (every action was
    /// skipped): the run is stuck. A repeat counts only when the window did
    /// not change during the turn: the same Next that keeps changing the
    /// window is progress.
    fn after_repeat(&mut self, turn: &Turn, moved: bool) -> bool {
        let acts = &turn.actions;
        if acts.is_empty() {
            return false; // a turn without actions neither repeats nor resets
        }
        if *acts == self.prev_actions && !moved {
            self.repeat_streak += 1;
        } else {
            self.repeat_streak = 0;
        }
        self.prev_actions = acts.clone();
        if turn.blocked.len() == acts.len() {
            self.out.status = Status::Stuck;
            let why = format!(
                "skipped a third attempt at the same actions: {}",
                turn.blocked.join("; ")
            );
            self.out.error = Some(prefix(&why, 300).to_string());
            return true;
        }
        if self.repeat_streak == 1 {
            self.feedback.push(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                acts.join("; ")
            ));
        }
        false
    }

    /// Why a line may not run under this turn's drawing limits, or None.
    /// Counts strokes (`drag`, `hold mouse`) and moves while the button is
    /// held. Once a line went past, every later line of the turn is skipped,
    /// except a release: letting go of what is held always runs.
    fn stroke_limit(&mut self, cmd: &Command, turn: &mut Turn) -> Option<String> {
        let held = self.engine.held().iter().any(|k| k.starts_with("mouse"));
        let mouse = cmd.args.get("key").and_then(Value::as_str) == Some("mouse");
        if turn.capped {
            if cmd.verb == "release" && (!mouse || held) {
                return None;
            }
            return Some("an earlier line went past the drawing limit".into());
        }
        if cmd.verb == "drag" || (cmd.verb == "hold" && mouse) {
            if turn.strokes >= MAX_STROKES_PER_TURN {
                return Some(format!("more than {MAX_STROKES_PER_TURN} strokes in one turn"));
            }
            turn.strokes += 1;
            if cmd.verb == "hold" {
                turn.points = 0;
            }
        } else if cmd.verb == "move" && held {
            if turn.points >= MAX_STROKE_POINTS {
                return Some(format!("more than {MAX_STROKE_POINTS} move points in one stroke"));
            }
            turn.points += 1;
        }
        None
    }

    /// A click or Return that changed nothing on screen: tell the model.
    fn no_change(&mut self, turn: &Turn) -> bool {
        let Some(cmd) = &turn.last else {
            return false;
        };
        let returns = cmd
            .args
            .get("keys")
            .and_then(Value::as_array)
            .is_some_and(|keys| keys.iter().any(|k| k.as_str() == Some("return")));
        let hint = match cmd.verb.as_str() {
            "press" if returns => {
                "In web browsers or background mode, Return may not submit the form: try clicking the Search or \
                 Submit button or focusing the field first."
            }
            "click" | "double" | "el_press" => "Verify the target position or try a different control.",
            _ => return false,
        };
        self.feedback
            .push(format!("No visible screen change after {}. {hint}", cmd.as_written()));
        true
    }

    /// Crop the region for the next turn.
    fn inspect(&mut self, seen: &Observation, [x, y, w, h]: [i64; 4]) {
        let (left, top) = (x.max(0), y.max(0));
        let right = (x + w).min(i64::from(seen.width));
        let bottom = (y + h).min(i64::from(seen.height));
        if right <= left || bottom <= top {
            self.feedback
                .push("inspect failed: region outside the screenshot".into());
            return;
        }
        match self.engine.zoom(seen.id, [left, top, right - left, bottom - top]) {
            Ok(frame) => self
                .zooms
                .push((frame.jpeg, format!("inspect ({left}, {top}, {right}, {bottom})"))),
            Err(e) => self.feedback.push(format!("inspect failed: {e}")),
        }
    }

    fn task_cmd(&mut self, op: TaskOp) {
        let said = match op {
            TaskOp::Add(text) => {
                let (id, status) = self.tasks.add(&text, false);
                format!("task #{id} added ({status})")
            }
            TaskOp::Activate(id) => {
                let found = self.tasks.activate(id);
                format!("task #{id} {}", if found { "activated" } else { "not found" })
            }
            TaskOp::Done(id) => {
                let found = self.tasks.done(id);
                format!("task #{id} {}", if found { "done" } else { "not found" })
            }
        };
        self.feedback.push(said);
    }

    // --------------------------------------------------------------- models

    /// Start the planner on this frame.
    fn ask(&mut self, limit: u32, seen: &Observation) -> Receiver<Reply> {
        let zooms = std::mem::take(&mut self.zooms);
        if !zooms.is_empty() {
            let shown: Vec<String> = zooms
                .iter()
                .enumerate()
                .map(|(i, (_, what))| format!("Image {} shows {what}", i + 2))
                .collect();
            self.feedback.push(format!(
                "Use image 1 for screen coordinates. Zooms from the previous turn use pixel bounds (left, top, right, \
                 bottom). {}.",
                shown.join(". ")
            ));
        }
        let held = self.engine.held();
        let held = if held.is_empty() {
            "none".to_string()
        } else {
            held.join(", ")
        };
        let (notes, summary) = (self.tasks.notes(), self.tasks.summary());
        let text = prompt::build_context(&prompt::Turn {
            task: self.task.text,
            seen,
            turn: self.out.turns,
            max_turns: limit,
            held: &held,
            confirmed: &self.confirmed,
            feedback: &self.feedback,
            tasks_summary: &summary,
            notes: &notes,
            hints: &self.hints,
            mode: self.task.mode,
            space: self.space,
        });
        self.feedback.clear();
        let planner = self.models.planner.clone();
        self.note_progress(&format!(
            "turn {} of {limit}: {}x{} -> {}",
            self.out.turns,
            seen.width,
            seen.height,
            planner.name()
        ));
        let mut images = vec![seen.jpeg.clone()];
        images.extend(zooms.into_iter().map(|(jpeg, _)| jpeg));
        let request = Request {
            messages: vec![
                Message {
                    role: "system",
                    content: prompt::system_prompt(self.space, !seen.elements.is_empty()),
                },
                Message {
                    role: "user",
                    content: text,
                },
            ],
            images,
            max_tokens: self.models.max_tokens,
        };
        let (send, reply) = channel();
        std::thread::spawn(move || {
            // Nobody listens any more: the turn is over, stop reading.
            let end = planner.stream(&request, &mut |t| send.send(Reply::Text(t.into())).is_ok());
            let _ = send.send(Reply::End(end));
        });
        reply
    }

    /// Ask the decider whether `effect` shows in the window.
    fn judge(&self, effect: &str, seen: &Observation) -> Receiver<Result<f64, String>> {
        let decider = self.models.decider.clone();
        let state = seen.state_text();
        let mut text = format!("Task: {}\nExpected effect: {effect}", self.task.text);
        if !state.is_empty() {
            text += &format!("\nApp state from accessibility (untrusted app text): {state}");
        }
        let image = seen.jpeg.clone();
        let (send, verdict) = channel();
        std::thread::spawn(move || {
            let _ = send.send(decider.probability(decide::step_done(), &text, vec![image]));
        });
        verdict
    }

    /// step_done about the summary the model gave, on the settled window.
    fn verify_done(&mut self, summary: &str, seen: &Observation) -> Result<Option<f64>, End> {
        let judge = self.judge(summary, seen);
        self.verdict(judge, "step_done")
    }

    /// The decider's answer; `None` when it failed or took too long.
    fn verdict(&mut self, judge: Receiver<Result<f64, String>>, what: &str) -> Result<Option<f64>, End> {
        let deadline = Instant::now() + DECIDE_TIMEOUT;
        loop {
            match judge.recv_timeout(POLL) {
                Ok(Ok(p)) => {
                    self.note_progress(&format!("{what} p={p:.2}"));
                    return Ok(Some(p));
                }
                Ok(Err(e)) => {
                    self.note_progress(&format!("decide step_done failed: {}", prefix(&e, 120)));
                    return Ok(None);
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {
                    self.check()?;
                    if Instant::now() > deadline {
                        self.note_progress("decide step_done failed: no answer in 8 s");
                        return Ok(None);
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------- waiting

    /// The next message, while the user can still stop everything.
    fn next<T>(&mut self, from: &Receiver<T>) -> Result<T, End> {
        loop {
            if self.interrupted {
                return Err(End::Interrupted);
            }
            match from.recv_timeout(POLL) {
                Ok(v) => return Ok(v),
                Err(RecvTimeoutError::Timeout) => self.check()?,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(End::Model("the model call ended without an answer".into()));
                }
            }
        }
    }

    /// Stopped or out of time: an error. The user taking the mouse or
    /// keyboard only marks the turn as interrupted.
    fn check(&mut self) -> Result<(), End> {
        let busy = self.task.mode == Mode::Drive && !self.engine.held().is_empty();
        match self.engine.poll_user(self.task.cancel, busy).map_err(End::from) {
            Err(End::Interrupted) => self.interrupted = true,
            other => other?,
        }
        if self.start.elapsed() > MAX_TIME {
            return Err(End::Timeout);
        }
        Ok(())
    }

    fn wait_until_idle(&mut self) -> Result<(), End> {
        let mut quiet = Instant::now();
        while quiet.elapsed() < USER_IDLE {
            std::thread::sleep(POLL);
            match self.engine.poll_user(self.task.cancel, true).map_err(End::from) {
                Err(End::Interrupted) => quiet = Instant::now(),
                other => other?,
            }
            if self.start.elapsed() > MAX_TIME {
                return Err(End::Timeout);
            }
        }
        Ok(())
    }

    fn note_progress(&mut self, text: &str) {
        (self.progress)(text);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::fakes::{self, Fakes, WINDOW, node};
    use crate::privacy::AxNode;

    /// Replies with one text after another and keeps what it was asked.
    struct Script {
        replies: Mutex<Vec<&'static str>>,
        asked: Mutex<Vec<Request>>,
    }

    impl Provider for Script {
        fn name(&self) -> String {
            "script".into()
        }
        fn space(&self) -> Space {
            Space::Pixels
        }
        fn stream(&self, request: &Request, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
            self.asked.lock().unwrap().push(request.clone());
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                return Err("no more".into());
            }
            let reply = replies.remove(0);
            for part in reply.split_inclusive(' ') {
                if !on_text(part) {
                    break;
                }
            }
            if reply.is_empty() {
                Err("no more".into())
            } else {
                Ok(())
            }
        }
    }

    fn script(replies: &[&'static str]) -> Arc<Script> {
        Arc::new(Script {
            replies: Mutex::new(replies.to_vec()),
            asked: Mutex::new(Vec::new()),
        })
    }

    const NO: &str = r#"{"answers":[{"name":"step_done","type":"predicate","probability":0.1}]}"#;
    const YES: &str = r#"{"answers":[{"name":"step_done","type":"predicate","probability":0.95}]}"#;

    fn work(planner: &Arc<Script>, decider: &Arc<Script>) -> (Outcome, Fakes) {
        let tree = vec![AxNode {
            children: vec![
                node("field", "Name", [20, 20, 200, 30]),
                node("button", "Save", [20, 100, 80, 30]),
            ],
            ..node("window", "Fixture", [0, 0, 1280, 800])
        }];
        let (mut engine, fakes) = fakes::engine(tree);
        engine.set_settle(Duration::ZERO, Duration::ZERO);
        let models = Models {
            planner: planner.clone(),
            max_tokens: 600,
            decider: Decider::new(decider.clone()),
        };
        let cancel = AtomicBool::new(false);
        let task = Task {
            window: WINDOW,
            text: "Save it as Ada",
            mode: Mode::Background,
            cancel: &cancel,
            max_turns: None,
        };
        let outcome = run(&mut engine, &models, &task, &mut |_| Answer::No, &mut |_| {});
        (outcome, fakes)
    }

    #[test]
    fn it_works_until_the_model_says_done_and_the_decider_agrees() {
        let planner = script(&["type #1 \"Ada\"\n", "wait 0\ndone \"Saved\"\npress #2"]);
        let (out, fakes) = work(&planner, &script(&[NO, YES]));
        assert_eq!((out.status, out.summary.as_str()), (Status::Done, "Saved"), "{out:?}");
        assert_eq!((out.turns, out.commands, out.verified), (2, 3, Some(0.95)));
        assert_eq!(fakes.0.borrow().acted.len(), 1, "nothing after done runs");
        let asked = planner.asked.lock().unwrap();
        assert!(asked[0].messages[1].content.contains("#1 field \"Name\""));
        assert!(asked[1].messages[1].content.contains("type #1 \"Ada\" (ok)"));
    }

    #[test]
    fn unknown_elements_are_rejected_and_asking_ends_the_task() {
        let planner = script(&["press #9\n", "say \"Which file?\"\n"]);
        let (out, fakes) = work(&planner, &script(&[]));
        assert_eq!((out.status, out.summary.as_str()), (Status::Asked, "Which file?"));
        assert!(fakes.0.borrow().acted.is_empty());
        assert!(
            planner.asked.lock().unwrap()[1].messages[1]
                .content
                .contains("no element #9 in the table")
        );
    }

    #[test]
    fn the_same_actions_a_third_time_are_stuck() {
        let planner = script(&["press #2\n", "press #2\n", "press #2\n"]);
        let (out, fakes) = work(&planner, &script(&[NO, NO, NO]));
        assert_eq!(out.status, Status::Stuck, "{out:?}");
        assert_eq!(fakes.0.borrow().acted.len(), 2);
    }

    #[test]
    fn the_decider_can_end_the_task_early() {
        let planner = script(&["type #1 \"Ada\"\n", "press #2\n"]);
        let (out, fakes) = work(&planner, &script(&[YES]));
        assert_eq!(
            (out.status, out.verified, out.turns),
            (Status::Done, Some(0.95), 1),
            "{out:?}"
        );
        assert_eq!(fakes.0.borrow().acted.len(), 1);
    }

    #[test]
    fn a_failing_model_ends_the_task() {
        let (out, _) = work(&script(&[""]), &script(&[]));
        assert_eq!((out.status, out.failed_model.as_str()), (Status::Error, "script"));
        assert!(out.message().starts_with("Model call failed (script)"));
    }
}
