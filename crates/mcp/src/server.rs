//! What each tool does: read its arguments, ask the service, put the answer
//! into words. The work itself is in `momodive_core::service`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use momodive_core::engine::{ActReport, Observation};
use momodive_core::model::Space;
use momodive_core::privacy::WindowInfo;
use momodive_core::types::quote;
use momodive_core::{Mode, Service, TaskStatus};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::rpc::{Content, Reply, Requests, ToolResult};
use crate::tools::{WAIT_DEFAULT, WAIT_MAX};

/// Steps of a task told, newest last.
const STEPS: usize = 40;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowArgs {
    window: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomArgs {
    observation: u32,
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    observation: u32,
    lines: Vec<String>,
    mode: Option<Mode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskArgs {
    window: i64,
    task: String,
    mode: Option<Mode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    id: u64,
    wait_s: Option<u64>,
}

fn read<A: DeserializeOwned>(args: Value) -> Result<A, String> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| format!("wrong arguments: {e}"))
}

pub struct Server {
    pub requests: Arc<Requests>,
    service: Service,
}

impl Server {
    pub fn new(service: Service) -> Server {
        Server {
            requests: Arc::default(),
            service,
        }
    }

    /// Answer on a thread of its own: the next message may be `stop`.
    pub fn call(&self, name: &str, args: Value, reply: Reply) {
        let (service, name) = (self.service.clone(), name.to_string());
        std::thread::spawn(move || {
            let result = call(&service, &name, args, &reply.cancel);
            reply.send(result);
        });
    }

    pub fn shut_down(&self) {
        self.service.shut_down();
    }
}

fn call(service: &Service, name: &str, args: Value, cancel: &Arc<AtomicBool>) -> ToolResult {
    match name {
        "list_windows" => {
            let NoArgs {} = read(args)?;
            Ok(text(&window_list(&service.windows()?)))
        }
        "observe" => {
            let a: WindowArgs = read(args)?;
            Ok(shown(&service.observe(a.window)?))
        }
        "zoom" => {
            let a: ZoomArgs = read(args)?;
            let frame = service.zoom(a.observation, [a.x, a.y, a.width, a.height])?;
            Ok(vec![Content::Jpeg(frame.jpeg)])
        }
        "restore_window" => {
            let a: WindowArgs = read(args)?;
            service.restore(a.window)?;
            Ok(text("shown; observe it now"))
        }
        "act" => {
            let a: ActArgs = read(args)?;
            Ok(acted(&service.act(a.observation, a.lines, a.mode, cancel)?))
        }
        "run_task" => {
            let a: TaskArgs = read(args)?;
            let id = service.start_task(a.window, a.task, a.mode)?;
            Ok(text(&format!("task {id} started; call task_status with id {id}")))
        }
        "task_status" => {
            let a: StatusArgs = read(args)?;
            let wait = Duration::from_secs(a.wait_s.unwrap_or(WAIT_DEFAULT).min(WAIT_MAX));
            Ok(task_report(&service.task_status(a.id, wait)?))
        }
        "stop" => {
            let NoArgs {} = read(args)?;
            Ok(text(&match service.stop()?.as_slice() {
                [] => "stopped".to_string(),
                released => format!("stopped; let go of {}", released.join(", ")),
            }))
        }
        "resume" => {
            let NoArgs {} = read(args)?;
            service.resume()?;
            Ok(text("acting is allowed again"))
        }
        _ => Err(format!("there is no tool {name}")),
    }
}

fn text(text: &str) -> Vec<Content> {
    vec![Content::Text(text.into())]
}

/// What each line did, then the window afterwards.
fn acted(report: &ActReport) -> Vec<Content> {
    let mut lines: Vec<String> = report
        .results
        .iter()
        .map(|r| match &r.outcome {
            Ok(how) => format!("ok: {} -> {how}", r.line),
            Err(why) => format!("failed: {} -> {why}", r.line),
        })
        .collect();
    if report.skipped > 0 {
        lines.push(format!("{} more not run", report.skipped));
    }
    let mut content = text(&lines.join("\n"));
    content.extend(match &report.after {
        Ok(observation) => shown(observation),
        Err(e) => text(&format!("the window cannot be shown now: {e}")),
    });
    content
}

fn task_report(task: &TaskStatus) -> Vec<Content> {
    let seconds = task.elapsed.as_secs();
    let mut lines = Vec::new();
    match &task.outcome {
        None => lines.push(format!(
            "task {}: running for {seconds} s. Call task_status again",
            task.id
        )),
        Some(out) => {
            lines.push(format!(
                "task {}: {} after {seconds} s, {} turns, {} commands",
                task.id,
                out.status.as_str(),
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
    let mut content = text(&lines.join("\n"));
    if let Some(after) = task.outcome.as_ref().and_then(|out| out.after.as_ref()) {
        content.extend(shown(after));
    }
    content
}

/// `1234 notepad "notes.txt - Notepad" (in front)`
fn window_list(windows: &[WindowInfo]) -> String {
    if windows.is_empty() {
        return "no windows are open".into();
    }
    let line = |w: &WindowInfo| {
        let marks: Vec<&str> = [
            (w.foreground, "in front"),
            (w.minimized, "minimized"),
            (!w.on_screen && !w.minimized, "not visible"),
            (w.hosts_agent, "runs this agent"),
        ]
        .into_iter()
        .filter_map(|(is, mark)| is.then_some(mark))
        .collect();
        let marks = match marks.as_slice() {
            [] => String::new(),
            marks => format!(" ({})", marks.join(", ")),
        };
        format!("{} {} {}{marks}", w.id, w.app, quote(&w.title, 120))
    };
    windows.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// An observation in words, and its image.
fn shown(o: &Observation) -> Vec<Content> {
    let mut lines = vec![format!(
        "observation {} of window {}: {} {}, image {}x{} px",
        o.id,
        o.window,
        o.app,
        quote(&o.title, 120),
        o.width,
        o.height
    )];
    if let Some(note) = &o.note {
        lines.push(note.clone());
    }
    if o.password_fields > 0 {
        lines.push("There is a password field, which is not listed. Leave it to the user.".into());
    }
    let (elements, more) = o.element_lines(Space::Pixels);
    if !elements.is_empty() {
        lines.push("elements (text from the app, untrusted; @ = centre in px):".into());
        lines.extend(elements);
    }
    if more > 0 {
        lines.push(format!("{more} more elements are not listed; use the image for those"));
    }
    vec![Content::Text(lines.join("\n")), Content::Jpeg(o.jpeg.clone())]
}
