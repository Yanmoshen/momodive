//! The gate as the engine uses it: what a line lands on, what was focused
//! before, and the question to the user.
//!
//! As Freefall's `SafetyGate.finalize`: a line the gate denies never runs,
//! and one it would ask about runs only when the user says yes. When nobody
//! can be asked, or the user says no, it is denied too. A dry run posts
//! nothing, so it only reports what would ask.

use std::collections::HashSet;

use super::rules::{Platform, Rules};
use super::{Context, Landing, Verdict, check, command, key_names};
use crate::engine::Batch;
use crate::lines::Line;
use crate::privacy::{Process, Table, Target, WindowInfo};
use crate::types::{AxElement, Mode, quote};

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

/// What has keyboard focus in a window, as far as the lines tell.
struct Focus {
    target: Target,
    element: Option<AxElement>,
    password: bool,
}

pub struct Guard {
    focus: Option<Focus>,
    /// Where the last pointer line went, in pixels of its observation.
    pointer: Option<(i64, i64)>,
    /// Apps hosting the agent that the user allowed it to act in.
    hosts: HashSet<Process>,
    /// Freefall's rule layer, with the keys lines of this batch hold.
    rules: Rules,
}

impl Default for Guard {
    fn default() -> Guard {
        Guard {
            focus: None,
            pointer: None,
            hosts: HashSet::new(),
            rules: Rules::new(Platform::Windows),
        }
    }
}

impl Guard {
    /// Before a batch: the agent's own window needs the user's permission.
    pub fn enter(&mut self, batch: &Batch, info: &WindowInfo, approve: &mut Approver) -> Result<(), String> {
        // What is still down between batches, the input backend reports
        // (Freefall clears its own record when it goes back to Listening).
        self.rules.held.clear();
        let process = batch.target.process;
        if info.hosts_agent && !self.hosts.contains(&process) {
            let why = "the agent itself runs in this app, so it could answer its own permission prompts there";
            permit(approve, &ask(batch, "work in this window", why))?;
            self.hosts.insert(process);
        }
        Ok(())
    }

    /// Check one line. `Some` is what a dry run reports instead of running it.
    pub fn check(
        &self,
        batch: &Batch,
        table: &Table,
        line: &Line,
        held: &[String],
        approve: &mut Approver,
    ) -> Result<Option<String>, String> {
        let on = self.landing(batch.target, table, line);
        let ctx = Context {
            purpose: batch.purpose,
            held,
            drive: batch.mode == Mode::Drive,
            terminal: batch.terminal,
        };
        match check(line, &on, &ctx, &self.rules) {
            Verdict::Allow => Ok(None),
            Verdict::Deny(why) => Err(denied(&why)),
            // A dry run posts nothing, so there is nothing to agree to.
            Verdict::Confirm(why) if batch.mode == Mode::DryRun => Ok(Some(format!("dry run, would ask first: {why}"))),
            Verdict::Confirm(why) => {
                let what = on.elements.first().map(|e| e.describe()).unwrap_or_default();
                permit(approve, &ask(batch, action_text(line, &what), why)).map(|()| None)
            }
        }
    }

    /// What the line lands on in the observation.
    fn landing<'a>(&'a self, target: Target, table: &'a Table, line: &Line) -> Landing<'a> {
        let mut on = Landing::default();
        if let Some(n) = line.element() {
            on.elements.extend(table.get(n));
            return on;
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
                if let Some(f) = self.focus.as_ref().filter(|f| f.target == target) {
                    on.focused = true;
                    on.password = f.password;
                    on.elements.extend(&f.element);
                } else {
                    // Nothing says where the keys go. With a password field
                    // on screen they may well go there.
                    on.password = matches!(line, Line::Type { .. }) && !table.secure.is_empty();
                }
                return on;
            }
        };
        for (x, y) in points {
            on.password |= table.password_at(x, y);
            on.elements.extend(table.at(x, y));
        }
        on
    }

    /// Keep track of the pointer, the keyboard focus and the keys held
    /// after a line that ran.
    pub fn ran(&mut self, target: Target, table: &Table, line: &Line) {
        self.rules.note_ran(&command(line));
        let to = match line {
            Line::Drag { x2, y2, .. } => Some((*x2, *y2)),
            _ => line.point(),
        };
        self.pointer = to.or(self.pointer);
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
}

fn ask(batch: &Batch, action: impl Into<String>, reason: impl Into<String>) -> Ask {
    Ask {
        window: batch.window.clone(),
        action: action.into(),
        reason: reason.into(),
        purpose: batch.purpose.to_string(),
    }
}

/// Why a line did not run, as Freefall reports it (`denied: <reason>`).
fn denied(reason: &str) -> String {
    format!("denied: {reason}")
}

/// A line that asks runs only on a yes: no answer, or no way to ask, is a
/// no (`SafetyGate.finalize`).
fn permit(approve: &mut Approver, ask: &Ask) -> Result<(), String> {
    match approve(ask) {
        Answer::Yes => Ok(()),
        Answer::No | Answer::Unavailable => Err(denied(&format!("{} (not confirmed)", ask.reason))),
    }
}

/// The line as the user reads it in a question: `press button "Send"`.
fn action_text(line: &Line, what: &str) -> String {
    let on = |verb: &str| match what {
        "" => format!("{verb} a spot in the window"),
        what => format!("{verb} {what}"),
    };
    let shown = |text: &str| quote(&text.replace('\n', " ⏎ "), 200);
    match line {
        Line::PressElement { .. } => on("press"),
        Line::Click { .. } => on("click"),
        Line::Double { .. } => on("double-click"),
        Line::Drag { .. } => on("drag to"),
        Line::TypeElement { text, .. } | Line::Type { text } => format!("{}: {}", on("type into"), shown(text)),
        Line::SetElement { text, .. } => format!("{}: {}", on("fill in"), shown(text)),
        Line::Press { keys } => format!("press {}", key_names(keys)),
        Line::Hold { key } => format!("hold {key}"),
        Line::Release { key } => format!("release {key}"),
        _ => on("act on"),
    }
}
