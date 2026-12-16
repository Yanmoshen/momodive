//! What each tool does: read its arguments, hand the work to the engine's
//! thread, put the result into words.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use momodive_core::brain::{self, Models};
use momodive_core::engine::{ActRequest, Engine, Observation};
use momodive_core::model::config::Config;
use momodive_core::model::{Http, Space};
use momodive_core::privacy::WindowInfo;
use momodive_core::types::quote;
use momodive_core::worker::Worker;
use momodive_core::{Answer, Mode};
use momodive_windows::win;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::lock;
use crate::rpc::{Content, Reply, Requests, ToolResult};
use crate::tasks::Tasks;
use crate::tools::{WAIT_DEFAULT, WAIT_MAX};

/// How long a closing server waits for the engine to let go of everything.
const SHUT_DOWN: Duration = Duration::from_secs(5);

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
    tasks: Arc<Tasks>,
    /// Started by the first call that needs it, so that listing the tools is
    /// quick and a failure reaches the model.
    worker: Mutex<Option<Worker>>,
    http: Arc<dyn Http>,
}

impl Server {
    pub fn new() -> Server {
        Server {
            requests: Arc::default(),
            tasks: Arc::default(),
            worker: Mutex::new(None),
            http: Arc::new(win::http::WinHttp::default()),
        }
    }

    pub fn call(&self, name: &str, args: Value, reply: Reply) {
        match name {
            "list_windows" => self.on_engine(args, reply, |engine, _: NoArgs, _| {
                Ok(vec![Content::Text(window_list(&engine.windows()))])
            }),
            "observe" => self.on_engine(args, reply, |engine, a: WindowArgs, _| {
                Ok(shown(&engine.observe(a.window)?))
            }),
            "zoom" => self.on_engine(args, reply, |engine, a: ZoomArgs, _| {
                let frame = engine.zoom(a.observation, [a.x, a.y, a.width, a.height])?;
                Ok(vec![Content::Jpeg(frame.jpeg)])
            }),
            "restore_window" => self.on_engine(args, reply, |engine, a: WindowArgs, _| {
                engine.restore(a.window)?;
                Ok(text("shown; observe it now"))
            }),
            "act" => self.on_engine(args, reply, act),
            "run_task" => reply.send(self.run_task(args)),
            "task_status" => self.task_status(args, reply),
            "stop" => self.stop(args, reply),
            "resume" => self.on_engine(args, reply, |engine, _: NoArgs, _| {
                engine.resume();
                Ok(text("acting is allowed again"))
            }),
            _ => reply.send(Err(format!("there is no tool {name}"))),
        }
    }

    fn worker(&self) -> Result<Worker, String> {
        let mut worker = lock(&self.worker);
        if let Some(w) = &*worker {
            return Ok(w.clone());
        }
        let started = Worker::start(|| {
            win::init()?;
            Ok(Engine::new(win::backends()?))
        })
        .map_err(|e| format!("momodive cannot start on this computer: {e}"))?;
        Ok(worker.insert(started).clone())
    }

    /// Queue work on the engine's thread. When that thread is gone, the next
    /// call starts another.
    fn queue(&self, work: impl FnOnce(&mut Engine) + Send + 'static) -> Result<(), String> {
        let queued = self.worker()?.call(work, |()| ());
        if queued.is_err() {
            *lock(&self.worker) = None;
        }
        queued
    }

    fn on_engine<A: DeserializeOwned + Send + 'static>(
        &self,
        args: Value,
        reply: Reply,
        work: impl FnOnce(&mut Engine, A, &AtomicBool) -> ToolResult + Send + 'static,
    ) {
        let ready = || {
            let args = read(args)?;
            self.tasks.none_running()?;
            self.worker()?;
            Ok(args)
        };
        let args = match ready() {
            Ok(args) => args,
            Err(e) => return reply.send(Err(e)),
        };
        // An unsent reply answers for itself when the engine is gone.
        let _ = self.queue(move |engine| {
            let result = work(engine, args, &reply.cancel);
            reply.send(result);
        });
    }

    fn run_task(&self, args: Value) -> ToolResult {
        let TaskArgs { window, task, mode } = read(args)?;
        self.tasks.none_running()?;
        let config = Config::load()?;
        let models = Models::new(&config, &self.http)?;
        let (real_input, max_turns) = (config.real_input(), config.max_turns());
        let running = self.tasks.start();
        let id = running.id;
        self.queue(move |engine| {
            engine.real_input = real_input;
            let task = brain::Task {
                window,
                text: &task,
                mode: mode.unwrap_or_default(),
                cancel: &running.cancel,
                max_turns,
            };
            let outcome = brain::run(engine, &models, &task, &mut |_| Answer::Unavailable, &mut |step| {
                running.step(step)
            });
            running.end(outcome);
        })?;
        Ok(text(&format!("task {id} started; call task_status with id {id}")))
    }

    fn task_status(&self, args: Value, reply: Reply) {
        let args: StatusArgs = match read(args) {
            Ok(args) => args,
            Err(e) => return reply.send(Err(e)),
        };
        let tasks = self.tasks.clone();
        let wait = Duration::from_secs(args.wait_s.unwrap_or(WAIT_DEFAULT).min(WAIT_MAX));
        // Waiting must not hold up the next message, which may be `stop`.
        std::thread::spawn(move || reply.send(tasks.status(args.id, wait)));
    }

    /// Everything running sees its flag; the answer comes once it has ended.
    fn stop(&self, args: Value, reply: Reply) {
        if let Err(e) = read::<NoArgs>(args) {
            return reply.send(Err(e));
        }
        self.tasks.stop();
        self.requests.stop();
        if lock(&self.worker).is_none() {
            return reply.send(Ok(text("nothing was running")));
        }
        let _ = self.queue(move |engine| {
            let released = engine.release_input();
            reply.send(Ok(text(&match released.as_slice() {
                [] => "stopped".to_string(),
                held => format!("stopped; let go of {}", held.join(", ")),
            })));
        });
    }

    /// The client is gone: stop, and leave no key or button down.
    pub fn shut_down(&self) {
        self.tasks.stop();
        self.requests.stop();
        if lock(&self.worker).is_none() {
            return;
        }
        let (done, ended) = channel();
        let queued = self.queue(move |engine| {
            engine.release_input();
            engine.idle();
            let _ = done.send(());
        });
        if queued.is_ok() {
            let _ = ended.recv_timeout(SHUT_DOWN);
        }
    }
}

fn act(engine: &mut Engine, args: ActArgs, cancel: &AtomicBool) -> ToolResult {
    let mode = args.mode.unwrap_or_default();
    engine.real_input = mode == Mode::Drive && Config::load()?.real_input();
    let request = ActRequest {
        observation: args.observation,
        lines: &args.lines,
        // Only the check for dangerous lines asks for it, and that is off.
        purpose: "",
        mode,
        cancel,
    };
    let report = engine.act(&request, &mut |_| Answer::Unavailable)?;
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
    let after = match &report.after {
        Ok(observation) => shown(observation),
        Err(e) => text(&format!("the window cannot be shown now: {e}")),
    };
    let mut content = text(&lines.join("\n"));
    content.extend(after);
    Ok(content)
}

fn text(text: &str) -> Vec<Content> {
    vec![Content::Text(text.into())]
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
pub fn shown(o: &Observation) -> Vec<Content> {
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
