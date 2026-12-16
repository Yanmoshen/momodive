//! Tasks handed to the planner: started by `run_task`, worked on by the
//! engine's thread, asked about by `task_status`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use momodive_core::brain::{Outcome, Status};

use crate::lock;
use crate::rpc::{Content, ToolResult};
use crate::server::shown;

/// Tasks that can still be asked about.
const KEEP: usize = 8;
/// Steps told, newest last.
const STEPS: usize = 40;

struct Task {
    id: u64,
    cancel: Arc<AtomicBool>,
    start: Instant,
    steps: Vec<String>,
    /// How it ended, and after how long.
    end: Option<(Outcome, Duration)>,
}

#[derive(Default)]
struct List {
    next: u64,
    tasks: VecDeque<Task>,
}

#[derive(Default)]
pub struct Tasks {
    list: Mutex<List>,
    ended: Condvar,
}

impl Tasks {
    /// The engine does one thing at a time: an error while a task runs.
    pub fn none_running(&self) -> Result<(), String> {
        match lock(&self.list).tasks.iter().find(|t| t.end.is_none()) {
            Some(t) => Err(format!(
                "task {} is running; wait for it with task_status, or call stop",
                t.id
            )),
            None => Ok(()),
        }
    }

    pub fn start(self: &Arc<Self>) -> Running {
        let mut list = lock(&self.list);
        list.next += 1;
        let (id, cancel) = (list.next, Arc::new(AtomicBool::new(false)));
        list.tasks.push_back(Task {
            id,
            cancel: cancel.clone(),
            start: Instant::now(),
            steps: Vec::new(),
            end: None,
        });
        if list.tasks.len() > KEEP {
            list.tasks.pop_front();
        }
        Running {
            tasks: self.clone(),
            id,
            cancel,
        }
    }

    pub fn stop(&self) {
        for t in &lock(&self.list).tasks {
            t.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Wait up to `wait` for a task to end, then tell how it stands.
    pub fn status(&self, id: u64, wait: Duration) -> ToolResult {
        let running = |l: &mut List| l.tasks.iter().any(|t| t.id == id && t.end.is_none());
        let (list, _) = self
            .ended
            .wait_timeout_while(lock(&self.list), wait, running)
            .unwrap_or_else(PoisonError::into_inner);
        let task = list
            .tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("there is no task {id}"))?;
        Ok(report(task))
    }

    fn change(&self, id: u64, change: impl FnOnce(&mut Task)) {
        if let Some(task) = lock(&self.list).tasks.iter_mut().find(|t| t.id == id) {
            change(task);
        }
    }
}

fn report(task: &Task) -> Vec<Content> {
    let mut lines = Vec::new();
    match &task.end {
        None => lines.push(format!(
            "task {}: running for {} s. Call task_status again",
            task.id,
            task.start.elapsed().as_secs()
        )),
        Some((out, took)) => {
            lines.push(format!(
                "task {}: {} after {} s, {} turns, {} commands",
                task.id,
                out.status.as_str(),
                took.as_secs(),
                out.turns,
                out.commands
            ));
            if !out.summary.is_empty() {
                lines.push(format!("it says: {}", out.summary));
            }
            if let Some(why) = &out.error {
                lines.push(format!("because: {why}"));
            }
            if let Some(p) = out.verified {
                lines.push(format!("the decider gives it {:.0}% to be done", p * 100.0));
            }
        }
    }
    let skip = task.steps.len().saturating_sub(STEPS);
    lines.push("steps:".into());
    if skip > 0 {
        lines.push(format!("({skip} earlier ones not shown)"));
    }
    lines.extend_from_slice(&task.steps[skip..]);
    let mut content = vec![Content::Text(lines.join("\n"))];
    if let Some((out, _)) = &task.end
        && let Some(after) = &out.after
    {
        content.extend(shown(after));
    }
    content
}

/// A task being worked on. However the work ends, the task ends with it.
pub struct Running {
    tasks: Arc<Tasks>,
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
}

impl Running {
    pub fn step(&self, text: &str) {
        self.tasks.change(self.id, |t| t.steps.push(text.into()));
    }

    pub fn end(&self, outcome: Outcome) {
        self.tasks.change(self.id, |t| {
            if t.end.is_none() {
                t.end = Some((outcome, t.start.elapsed()));
            }
        });
        self.tasks.ended.notify_all();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Does nothing after `end`.
        self.end(Outcome {
            status: Status::Error,
            summary: String::new(),
            error: Some("momodive's engine stopped while working on it".into()),
            verified: None,
            turns: 0,
            commands: 0,
            after: None,
        });
    }
}
