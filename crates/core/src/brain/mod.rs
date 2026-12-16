//! The planner: give it a task and it works until the task is done. The same
//! loop runs behind every front end.
//!
//! Each turn the model gets the newest screenshot, the element list and what
//! happened so far, and writes command lines. Every line runs as soon as it
//! is complete, while the model keeps writing. Then the window settles and the
//! next turn starts, until the model says `done`.
//!
//! Follows Freefall's `brain/loop.py`, and `server/dispatch.py` for what a
//! refused line means. The model's reply comes from a thread of its own, so a
//! stop by the user never waits for the network.

pub mod prompt;
pub mod stream;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use crate::engine::{Batch, Engine, Observation};
use crate::gate::guard::{Answer, Ask};
use crate::lines::Line;
use crate::model::config::{Config, Role};
use crate::model::decide::{self, Decider};
use crate::model::openai_compatible::OpenAiCompatible;
use crate::model::{Http, Message, Provider, Request, Space};
use crate::types::Mode;

use stream::{LineParser, Parsed, Step};

/// Turns, when the user has not set a limit. Real input often needs more.
const MAX_TURNS: u32 = 6;
const DRIVE_MAX_TURNS: u32 = 10;
/// For the whole task.
const MAX_TIME: Duration = Duration::from_secs(120);
/// A `done` is believed from here on.
const DONE: f64 = 0.5;
/// The task ends from here on although the model has not said `done`.
const EARLY_DONE: f64 = 0.8;
/// Refused lines in a row before the task stops.
const MAX_RECOVERIES: u32 = 2;
/// After the user took the mouse: go on once they leave it alone this long.
const USER_IDLE: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(50);

/// The models a task needs.
#[derive(Clone)]
pub struct Models {
    pub planner: Arc<dyn Provider>,
    pub max_tokens: u32,
    /// Judges whether the task is done. Without it the planner's word counts.
    pub decider: Option<Decider>,
}

impl Models {
    pub fn new(config: &Config, http: &Arc<dyn Http>) -> Result<Models, String> {
        let planner = config.model(Role::Planner)?.ok_or_else(no_planner)?;
        let decider = config.model(Role::Decider)?;
        Ok(Models {
            max_tokens: planner.max_tokens,
            planner: Arc::new(OpenAiCompatible::new(planner, http.clone())),
            decider: decider.map(|d| Decider::new(Arc::new(OpenAiCompatible::new(d, http.clone())))),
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
    /// What the model says it did or asks.
    pub summary: String,
    pub error: Option<String>,
    /// The decider's probability that the task is done.
    pub verified: Option<f64>,
    pub turns: u32,
    pub commands: usize,
    /// The window at the end.
    pub after: Option<Observation>,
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
        notes: Vec::new(),
        said: Vec::new(),
        zooms: Vec::new(),
        previous: Vec::new(),
        repeats: 0,
        recoveries: 0,
        out: Outcome {
            status: Status::MaxTurns,
            summary: String::new(),
            error: None,
            verified: None,
            turns: 0,
            commands: 0,
            after: None,
        },
    };
    if let Err(end) = brain.run() {
        let (status, why) = match end {
            End::Stopped(why) => (Status::Stopped, why),
            End::Timeout => (Status::Timeout, format!("no end after {} seconds", MAX_TIME.as_secs())),
            End::Interrupted => (Status::Stopped, "interrupted".into()),
            End::Failed(why) => (Status::Error, why),
        };
        brain.out.status = status;
        brain.out.error = Some(why);
    }
    let Brain { engine, out, .. } = brain;
    engine.release_input();
    out
}

/// Why a task cannot go on.
enum End {
    Stopped(String),
    Timeout,
    Interrupted,
    Failed(String),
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
    /// Something was sent to the window.
    acted: bool,
    /// A line failed: the rest of the turn was planned on it, so it is skipped.
    refused: bool,
    done: Option<String>,
    said: bool,
    /// Anything but say and note.
    other: bool,
    /// Acting lines, and the ones skipped as repeats.
    actions: Vec<String>,
    blocked: Vec<String>,
    /// The last acting line that ran.
    last: Option<(String, Line)>,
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
    notes: Vec<String>,
    said: Vec<String>,
    /// Regions to show next turn, and what they are.
    zooms: Vec<(Vec<u8>, String)>,
    /// The acting lines of the last turn that had any, and how many turns in
    /// a row repeated them without changing the window.
    previous: Vec<String>,
    repeats: u32,
    recoveries: u32,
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
        let mut seen = self.engine.observe(self.task.window)?;
        let mut judge_first = false;
        while self.out.turns < limit {
            self.check()?;
            self.out.turns += 1;
            // The planner starts while the decider looks at the same frame;
            // its lines wait for the answer.
            let early = if judge_first {
                self.judge("everything the task asks for is complete.", &seen)
            } else {
                None
            };
            let reply = self.ask(limit, &seen);
            if let Some(early) = early
                && let Some(p) = self.verdict(&early)?
                && p >= EARLY_DONE
            {
                self.out.turns -= 1; // that turn never acted
                self.out.status = Status::Done;
                self.out.verified = Some(p);
                self.out.summary = format!("the decider judged the task complete (p={p:.2})");
                break;
            }
            let batch = self
                .engine
                .begin(seen.id, self.task.text, mode, self.task.cancel, &mut *self.approve)?;
            let mut turn = Turn::default();
            match self.turn(&batch, &seen, &reply, &mut turn) {
                Ok(()) => {}
                Err(End::Interrupted) => {
                    self.engine.release_input();
                    self.note_progress("the user took over; waiting until they are done");
                    self.wait_until_idle()?;
                    self.feedback
                        .push("The user interrupted; re-check the screen before acting.".into());
                    turn.refused = true;
                    turn.done = None;
                }
                Err(end) => {
                    self.out.after = Some(seen);
                    return Err(end);
                }
            }
            drop(reply); // what the model still writes is not read
            self.out.commands += turn.commands;

            // Let the window react before the next look.
            let now = if turn.acted {
                self.engine.settled(&batch)
            } else {
                self.engine.observe(self.task.window)
            };
            let before = std::mem::replace(
                &mut seen,
                match now {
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
                },
            );
            let changed = before.jpeg != seen.jpeg || before.elements != seen.elements;
            let no_effect = !dry && !changed && self.no_effect(&turn);

            if turn.done.is_none() && turn.said && !turn.other {
                // Another turn would only ask again on the same screen.
                self.out.status = Status::Asked;
                self.out.summary = self.said.last().cloned().unwrap_or_default();
                break;
            }
            if self.stuck(&turn, changed) {
                break;
            }
            if let Some(summary) = turn.done.take() {
                if self.finished(summary, no_effect, limit, &seen)? {
                    break;
                }
                judge_first = false;
                continue;
            }
            judge_first = turn.acted && !turn.refused && !dry;
        }
        self.out.after = Some(seen);
        Ok(())
    }

    /// Decide what a `done` is worth. False: go on.
    fn finished(&mut self, summary: String, no_effect: bool, limit: u32, seen: &Observation) -> Result<bool, End> {
        let more = self.out.turns < limit;
        self.out.summary = summary.clone();
        self.out.status = Status::Done;
        if self.task.mode == Mode::DryRun {
            return Ok(true);
        }
        if no_effect {
            if more {
                self.feedback.push(
                    "You wrote done, but your last action changed nothing on screen, so it did not take effect. If the \
                     task was already complete before it, reply with done alone; otherwise try another way."
                        .into(),
                );
                self.out.status = Status::MaxTurns;
                return Ok(false);
            }
            self.out.status = Status::Unverified;
            self.out.error = Some("the model said done, but its last action changed nothing on screen".into());
            return Ok(true);
        }
        let Some(judge) = self.judge(&summary, seen) else {
            return Ok(true); // no decider: the planner's word counts
        };
        self.out.verified = self.verdict(&judge)?;
        match self.out.verified {
            Some(p) if p >= DONE => Ok(true),
            Some(p) if more => {
                self.feedback.push(format!(
                    "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and continue."
                ));
                self.out.status = Status::MaxTurns;
                Ok(false)
            }
            // The action may have succeeded: no reason to repeat it.
            p => {
                self.out.status = Status::Unverified;
                self.out.error = Some(match p {
                    Some(p) => format!("the model said done, but the decider disagrees (p={p:.2})"),
                    None => "the model said done, but the decider gave no verdict".into(),
                });
                Ok(true)
            }
        }
    }

    // ------------------------------------------------------------- one turn

    /// Run the lines of one reply as they arrive.
    fn turn(&mut self, batch: &Batch, seen: &Observation, reply: &Receiver<Reply>, turn: &mut Turn) -> Result<(), End> {
        let mut parser = LineParser::new([seen.width, seen.height], self.space);
        loop {
            let (parsed, over) = match self.next(reply)? {
                Reply::Text(text) => (parser.feed(&text), false),
                Reply::End(Ok(())) => (parser.flush().into_iter().collect(), true),
                Reply::End(Err(e)) => return Err(End::Failed(format!("the planner model failed: {e}"))),
            };
            for p in parsed {
                match p {
                    Parsed::Rejected(raw, why) => {
                        self.note_progress(&format!("rejected {raw}: {why}"));
                        self.feedback.push(format!("rejected {raw:?}: {why}"));
                    }
                    Parsed::Step(raw, step) => {
                        turn.commands += 1;
                        self.step(batch, seen, raw, step, turn)?;
                    }
                }
                if turn.done.is_some() || turn.refused {
                    return Ok(()); // the lines after it never run
                }
            }
            if over {
                break;
            }
        }
        if turn.commands == 0 {
            self.feedback
                .push("Your last reply had no valid command lines. Reply with commands only.".into());
        }
        Ok(())
    }

    fn step(&mut self, batch: &Batch, seen: &Observation, raw: String, step: Step, turn: &mut Turn) -> Result<(), End> {
        turn.other |= !matches!(step, Step::Say(_) | Step::Note(_));
        match step {
            Step::Say(text) => {
                self.note_progress(&format!("says: {text}"));
                turn.said = true;
                self.said.push(text);
            }
            Step::Note(text) => self.notes.push(text),
            Step::Done(text) => turn.done = Some(if text.is_empty() { "done".into() } else { text }),
            Step::Inspect(rect) => match self.engine.zoom(seen.id, rect) {
                Ok(frame) => self.zooms.push((frame.jpeg, raw)),
                Err(e) => self.feedback.push(format!("{raw} failed: {e}")),
            },
            Step::Run(line) => self.act(batch, raw, line, turn)?,
        }
        Ok(())
    }

    fn act(&mut self, batch: &Batch, raw: String, line: Line, turn: &mut Turn) -> Result<(), End> {
        let acting = !matches!(line, Line::Wait { .. } | Line::Move { .. } | Line::Release { .. });
        if acting {
            turn.actions.push(raw.clone());
            let n = turn.actions.len();
            if self.repeats >= 1 && self.previous.get(..n) == Some(&turn.actions[..]) {
                self.confirmed.push(format!(
                    "{raw} (skipped: the same action already ran in the last two turns)"
                ));
                turn.blocked.push(raw);
                return Ok(());
            }
        }
        match self.engine.run(batch, &line, &mut *self.approve) {
            Ok(how) => {
                self.note_progress(&format!("{raw} -> {how}"));
                self.confirmed.push(format!("{raw} (ok)"));
                turn.acted |= !matches!(line, Line::Wait { .. });
                if acting {
                    self.recoveries = 0;
                    turn.last = Some((raw, line));
                }
                Ok(())
            }
            Err(e) => {
                self.note_progress(&format!("{raw} failed: {e}"));
                self.confirmed.push(format!("{raw} (error: {e})"));
                turn.refused = true;
                let hint = self.recovery(&e);
                match hint {
                    Some(hint) => {
                        self.feedback.push(format!(
                            "{raw} did not run ({e}). {hint} The rest of that turn was skipped."
                        ));
                        Ok(())
                    }
                    None => Err(e.into()),
                }
            }
        }
    }

    /// What to tell the model about a refused line when nothing was sent, so
    /// another try is safe. `None`: the task stops.
    fn recovery(&mut self, error: &str) -> Option<&'static str> {
        let code = error.split(':').next().unwrap_or_default().trim();
        if code == "stale_target" {
            return Some("The window changed: use the new screenshot and list.");
        }
        let hint = match code {
            "element_disabled" => "Look at the screenshot for what must happen first.",
            "background_focus" => "Click it by its position, or write into it with type #N or set #N.",
            "off_target_window" => "Use a point on the window itself.",
            "no_press_action" | "no_text_input" => "Use its position instead.",
            "bad_command" => "Do it another way.",
            _ => return None,
        };
        // Real input already moved things: as in Freefall, stop there.
        if self.task.mode == Mode::Drive || self.recoveries >= MAX_RECOVERIES {
            return None;
        }
        self.recoveries += 1;
        Some(hint)
    }

    /// A click or Return that changed nothing on screen: tell the model.
    fn no_effect(&mut self, turn: &Turn) -> bool {
        let Some((raw, line)) = &turn.last else {
            return false;
        };
        let hint = match line {
            Line::Press { keys } if keys.iter().any(|k| k == "return") => {
                "Return may not submit the form here: try pressing its Search or Submit button, or click the field first."
            }
            Line::Click { .. } | Line::Double { .. } | Line::PressElement { .. } => {
                "Verify the target position or try a different control."
            }
            _ => return false,
        };
        self.feedback
            .push(format!("No visible screen change after {raw}. {hint}"));
        true
    }

    /// Count turns that repeat the one before without changing anything. The
    /// second is warned about, the third never runs and ends the task.
    fn stuck(&mut self, turn: &Turn, changed: bool) -> bool {
        if turn.actions.is_empty() {
            return false;
        }
        self.repeats = if turn.actions == self.previous && !changed {
            self.repeats + 1
        } else {
            0
        };
        self.previous = turn.actions.clone();
        if turn.blocked.len() == turn.actions.len() {
            self.out.status = Status::Stuck;
            self.out.error = Some(format!(
                "skipped a third attempt at the same actions: {}",
                turn.blocked.join("; ")
            ));
            return true;
        }
        if self.repeats == 1 {
            self.feedback.push(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                turn.actions.join("; ")
            ));
        }
        false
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
                "Use image 1 for screen coordinates. Zooms from the previous turn: {}.",
                shown.join(". ")
            ));
        }
        let text = prompt::context(&prompt::Turn {
            task: self.task.text,
            seen,
            turn: self.out.turns,
            max_turns: limit,
            held: &self.engine.held(),
            confirmed: &self.confirmed,
            feedback: &self.feedback,
            notes: &self.notes,
            mode: self.task.mode,
            space: self.space,
        });
        self.feedback.clear();
        self.note_progress(&format!("turn {} of {limit}", self.out.turns));
        let mut images = vec![seen.jpeg.clone()];
        images.extend(zooms.into_iter().map(|(jpeg, _)| jpeg));
        let request = Request {
            messages: vec![
                Message {
                    role: "system",
                    content: prompt::system_prompt(self.space, !seen.elements.is_empty(), self.task.mode),
                },
                Message {
                    role: "user",
                    content: text,
                },
            ],
            images,
            max_tokens: self.models.max_tokens,
        };
        let planner = self.models.planner.clone();
        let (send, reply) = channel();
        std::thread::spawn(move || {
            // Nobody listens any more: the turn is over, stop reading.
            let end = planner.stream(&request, &mut |t| send.send(Reply::Text(t.into())).is_ok());
            let _ = send.send(Reply::End(end));
        });
        reply
    }

    /// Ask the decider whether `effect` can be seen. `None` without one.
    fn judge(&mut self, effect: &str, seen: &Observation) -> Option<Receiver<Result<f64, String>>> {
        let decider = self.models.decider.clone()?;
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
        Some(verdict)
    }

    /// The decider's answer; `None` when it failed.
    fn verdict(&mut self, judge: &Receiver<Result<f64, String>>) -> Result<Option<f64>, End> {
        match self.next(judge)? {
            Ok(p) => {
                self.note_progress(&format!("decider: done with p={p:.2}"));
                Ok(Some(p))
            }
            Err(e) => {
                self.note_progress(&format!("decider failed: {e}"));
                Ok(None)
            }
        }
    }

    // -------------------------------------------------------------- waiting

    /// The next message, while the user can still stop everything.
    fn next<T>(&mut self, from: &Receiver<T>) -> Result<T, End> {
        loop {
            match from.recv_timeout(POLL) {
                Ok(v) => return Ok(v),
                Err(RecvTimeoutError::Timeout) => self.check()?,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(End::Failed("the model call ended without an answer".into()));
                }
            }
        }
    }

    /// Stopped, out of time, or taken over while something is held down?
    fn check(&mut self) -> Result<(), End> {
        let busy = self.task.mode == Mode::Drive && !self.engine.held().is_empty();
        self.engine.poll_user(self.task.cancel, busy)?;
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
            let reply = self.replies.lock().unwrap().remove(0);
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

    fn work(planner: &Arc<Script>, decider: Option<&Arc<Script>>) -> (Outcome, Fakes) {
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
            decider: decider.map(|d| Decider::new(d.clone())),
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
    fn it_works_until_the_model_says_done() {
        let planner = script(&["set #1 \"Ada\"\n", "wait 0\ndone \"Saved\"\npress #2"]);
        let (out, fakes) = work(&planner, None);
        assert_eq!((out.status, out.summary.as_str()), (Status::Done, "Saved"), "{out:?}");
        assert_eq!((out.turns, out.commands, out.verified), (2, 3, None));
        assert_eq!(fakes.0.borrow().acted.len(), 1, "nothing after done runs");
        let asked = planner.asked.lock().unwrap();
        assert!(asked[0].messages[1].content.contains("#1 field \"Name\""));
        assert!(asked[1].messages[1].content.contains("set #1 \"Ada\" (ok)"));
    }

    #[test]
    fn a_refused_line_is_explained_and_tried_another_way() {
        let planner = script(&["focus #9\npress #2\n", "say \"Which file?\"\n"]);
        let (out, fakes) = work(&planner, None);
        assert_eq!((out.status, out.summary.as_str()), (Status::Asked, "Which file?"));
        assert!(fakes.0.borrow().acted.is_empty(), "the rest of the turn is skipped");
        assert!(
            planner.asked.lock().unwrap()[1].messages[1]
                .content
                .contains("stale_target")
        );
    }

    #[test]
    fn the_same_actions_a_third_time_are_stuck() {
        let planner = script(&["press #2\n", "press #2\n", "press #2\n"]);
        let (out, fakes) = work(&planner, None);
        assert_eq!(out.status, Status::Stuck, "{out:?}");
        assert_eq!(fakes.0.borrow().acted.len(), 2);
    }

    #[test]
    fn the_decider_can_end_the_task_or_send_it_back() {
        let no = r#"{"answers":[{"name":"step_done","type":"predicate","probability":0.1}]}"#;
        let yes = r#"{"answers":[{"name":"step_done","type":"predicate","probability":0.95}]}"#;
        let planner = script(&["wait 0\ndone \"Saved\"", "set #1 \"Ada\"\n", "press #2\n"]);
        let (out, fakes) = work(&planner, Some(&script(&[no, yes])));
        assert_eq!((out.status, out.verified), (Status::Done, Some(0.95)), "{out:?}");
        assert_eq!((out.turns, fakes.0.borrow().acted.len()), (2, 1));
    }

    #[test]
    fn a_failing_model_ends_the_task() {
        let (out, _) = work(&script(&[""]), None);
        assert_eq!(out.status, Status::Error);
        assert!(out.error.unwrap().contains("the planner model failed"));
    }
}
