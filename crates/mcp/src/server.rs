//! What each tool does: read its arguments, ask the service, put the answer
//! into words.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use momodive_core::brain::Status;
use momodive_core::engine::{ActReport, Observation};
use momodive_core::model::decide::Question;
use momodive_core::model::{Space, base64};
use momodive_core::privacy::WindowInfo;
use momodive_core::types::quote;
use momodive_core::{Mode, Service, TaskStatus};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::tools::{self, WAIT_DEFAULT, WAIT_MAX};

/// Steps of a task told, newest last.
const STEPS: usize = 40;

type Contents = Vec<ContentBlock>;

/// After a line the safety gate stopped: it would be stopped again.
const DENIED: &str = "The safety checks stopped a line; it did not run, and sending it again is denied again. \
                      Do the step another way, or leave it to the user.";
/// An error goes to the model, so it says what to do.
type ToolResult = Result<Contents, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveArgs {
    window: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowArgs {
    window: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomArgs {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    lines: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskArgs {
    text: String,
    window: Option<i64>,
    mode: Option<Mode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    id: u64,
    wait_s: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideArgs {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeArgs {
    mode: Mode,
}

fn read<A: DeserializeOwned>(args: Value) -> Result<A, String> {
    serde_json::from_value(args).map_err(|e| format!("wrong arguments: {e}"))
}

/// What the client's calls have in common, as in Freefall's session: which
/// window, which mode.
#[derive(Default)]
struct Session {
    window: Option<i64>,
    /// The last observation shown to the client.
    observation: Option<u32>,
    mode: Mode,
}

#[derive(Clone)]
pub struct Server {
    service: Service,
    session: Arc<Mutex<Session>>,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("momodive", env!("CARGO_PKG_VERSION")))
            .with_instructions(tools::INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools::list()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (server, flag) = (self.clone(), cancel.clone());
        let args = Value::Object(request.arguments.unwrap_or_default());
        // The service waits for the engine; that must not hold up `stop`.
        let mut work = tokio::task::spawn_blocking(move || server.call(&request.name, args, &flag));
        let done = tokio::select! {
            done = &mut work => done,
            // The client gave up on this call: stop it. Nobody reads the answer.
            () = context.ct.cancelled() => {
                cancel.store(true, Ordering::SeqCst);
                work.await
            }
        };
        let result = done.map_err(|_| ErrorData::internal_error("the tool failed", None))?;
        Ok(match result {
            Ok(content) => CallToolResult::success(content),
            Err(e) => CallToolResult::error(text(&e)),
        }
        .into())
    }
}

impl Server {
    pub fn new(service: Service) -> Server {
        Server {
            service,
            session: Arc::default(),
        }
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call(&self, name: &str, args: Value, cancel: &Arc<AtomicBool>) -> ToolResult {
        match name {
            "list_windows" => {
                let NoArgs {} = read(args)?;
                Ok(text(&window_list(&self.service.windows()?)))
            }
            "observe" => {
                let a: ObserveArgs = read(args)?;
                let seen = self.service.observe(self.window(a.window)?)?;
                Ok(self.show(&seen))
            }
            "act" => {
                let a: ActArgs = read(args)?;
                let (observation, mode) = {
                    let s = self.session();
                    (
                        s.observation.ok_or("nothing was observed yet; call observe first")?,
                        s.mode,
                    )
                };
                let report = self.service.act(observation, a.lines, Some(mode), cancel)?;
                Ok(self.acted(&report))
            }
            "zoom" => {
                let a: ZoomArgs = read(args)?;
                let observation = self.session().observation;
                let observation = observation.ok_or("nothing was observed yet; call observe first")?;
                let frame = self.service.zoom(observation, [a.x, a.y, a.width, a.height])?;
                Ok(vec![image(&frame.jpeg)])
            }
            "restore_window" => {
                let a: WindowArgs = read(args)?;
                self.service.restore(a.window)?;
                Ok(text("shown; observe it now"))
            }
            "run_task" => {
                let a: TaskArgs = read(args)?;
                let window = self.window(a.window)?;
                let mode = a.mode.unwrap_or(self.session().mode);
                let id = self.service.start_task(window, a.text, Some(mode))?;
                Ok(text(&format!("task {id} started; call task_status with id {id}")))
            }
            "task_status" => {
                let a: StatusArgs = read(args)?;
                let wait = Duration::from_secs(a.wait_s.unwrap_or(WAIT_DEFAULT).min(WAIT_MAX));
                let task = self.service.task_status(a.id, wait)?;
                Ok(self.task_report(&task))
            }
            "tasks" => {
                let NoArgs {} = read(args)?;
                let tasks = self.service.tasks();
                let lines: Vec<String> = tasks.iter().map(task_line).collect();
                Ok(text(
                    if lines.is_empty() {
                        "no tasks yet".into()
                    } else {
                        lines.join("\n")
                    }
                    .as_str(),
                ))
            }
            "decide" => {
                let a: DecideArgs = read(args)?;
                let answers = self.service.decide(self.window(None)?, &a.questions)?;
                let json = serde_json::to_string(&answers).map_err(|e| e.to_string())?;
                Ok(text(&json))
            }
            "stop" => {
                let NoArgs {} = read(args)?;
                Ok(text(&match self.service.stop()?.as_slice() {
                    [] => "stopped".to_string(),
                    released => format!("stopped; let go of {}", released.join(", ")),
                }))
            }
            "set_mode" => {
                let a: ModeArgs = read(args)?;
                self.service.check_mode(a.mode)?;
                self.session().mode = a.mode;
                Ok(text(&format!("mode: {}", a.mode.as_str())))
            }
            "resume" => {
                let NoArgs {} = read(args)?;
                self.service.resume()?;
                Ok(text("acting is allowed again"))
            }
            _ => Err(format!("there is no tool {name}")),
        }
    }

    /// The window named, which becomes the current one, or the current one.
    fn window(&self, named: Option<i64>) -> Result<i64, String> {
        let mut s = self.session();
        if let Some(window) = named
            && s.window != Some(window)
        {
            s.window = Some(window);
            s.observation = None;
        }
        s.window
            .ok_or_else(|| "no window is chosen yet; call list_windows, then observe one".into())
    }

    /// Show an observation, and make it the one to act on.
    fn show(&self, o: &Observation) -> Contents {
        let mut s = self.session();
        s.window = Some(o.window);
        s.observation = Some(o.id);
        shown(o, s.mode)
    }

    /// What each line did, then the window afterwards.
    fn acted(&self, report: &ActReport) -> Contents {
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
        if report
            .results
            .iter()
            .any(|r| r.outcome.as_ref().is_err_and(|e| e.starts_with("denied: ")))
        {
            lines.push(DENIED.into());
        }
        let mut content = text(&lines.join("\n"));
        content.extend(match &report.after {
            Ok(observation) => self.show(observation),
            Err(e) => text(&format!("the window cannot be shown now: {e}")),
        });
        content
    }

    fn task_report(&self, task: &TaskStatus) -> Contents {
        let mut lines = vec![task_line(task)];
        let Some(out) = &task.outcome else {
            lines[0] += ". Call task_status again";
            lines.extend(steps(task));
            return text(&lines.join("\n"));
        };
        match out.status {
            Status::Done | Status::Asked if !out.summary.is_empty() => {
                lines.push(format!("it says: {}", out.summary));
            }
            Status::Done | Status::Asked => {}
            // A stop names its cause in the message; a failed line is in the error.
            Status::Stopped => {
                lines.push(out.message());
                if let Some(why) = &out.error {
                    lines.push(format!("because: {why}"));
                }
            }
            _ => lines.push(out.note()),
        }
        if let Some(p) = out.verified {
            lines.push(format!("the decider gives it {:.0}% to be done", p * 100.0));
        }
        lines.extend(steps(task));
        let mut content = text(&lines.join("\n"));
        if let Some(after) = &out.after {
            let newer = self.session().observation.is_none_or(|seen| after.id > seen);
            content.extend(if newer {
                self.show(after)
            } else {
                shown(after, task.mode)
            });
        }
        content
    }
}

fn text(text: &str) -> Contents {
    vec![ContentBlock::text(text)]
}

fn image(jpeg: &[u8]) -> ContentBlock {
    ContentBlock::image(base64(jpeg), "image/jpeg")
}

/// An observation in words, and its image.
fn shown(o: &Observation, mode: Mode) -> Contents {
    let mut lines = vec![format!(
        "observation {} of window {}: {} {}, image {}x{} px, {} mode",
        o.id,
        o.window,
        o.app,
        quote(&o.title, 120),
        o.width,
        o.height,
        mode.as_str()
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
    vec![ContentBlock::text(lines.join("\n")), image(&o.jpeg)]
}

/// `task 3 (window 1234, background) done after 12 s, 2 turns, 5 commands: "..."`
fn task_line(task: &TaskStatus) -> String {
    let seconds = task.elapsed.as_secs();
    let state = match &task.outcome {
        None => format!("running for {seconds} s"),
        Some(out) => format!(
            "{} after {seconds} s, {} turns, {} commands",
            out.status.as_str(),
            out.turns,
            out.commands
        ),
    };
    format!(
        "task {} (window {}, {}) {state}: {}",
        task.id,
        task.window,
        task.mode.as_str(),
        quote(&task.text, 120)
    )
}

fn steps(task: &TaskStatus) -> Vec<String> {
    let skip = task.steps.len().saturating_sub(STEPS);
    let mut lines = vec!["steps:".to_string()];
    if skip > 0 {
        lines.push(format!("({skip} earlier ones not shown)"));
    }
    lines.extend_from_slice(&task.steps[skip..]);
    lines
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
