//! momodive as a service: what a front end calls. The MCP server and the
//! desktop app both use this and nothing below it, so they run the same
//! tasks, the same way.
//!
//! One engine does one thing at a time, on its own thread ([`crate::worker`]).
//! Every call here waits for its answer; [`Service::stop`] is seen by the
//! work that runs, and may come from any thread. The results are data, and
//! each front end puts them in its own words.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::acting;
use crate::backend::Frame;
use crate::brain::{self, Models, Outcome, Status};
use crate::engine::{ActReport, ActRequest, Engine, Observation, REAL_INPUT_OFF};
use crate::gate::guard::{Answer, Ask};
use crate::model::Http;
use crate::model::config::Config;
use crate::model::decide::{Answer as Decision, Question};
use crate::privacy::WindowInfo;
use crate::types::Mode;
use crate::worker::Worker;

/// Tasks that can still be asked about; older ones are forgotten.
const KEEP_TASKS: usize = 20;
/// How long a closing front end waits for the engine to let go of everything.
const SHUT_DOWN: Duration = Duration::from_secs(5);

const ENGINE_STOPPED: &str =
    "momodive's engine stopped while working on this. It starts again with the next call; look at the window first";

/// How a task stands.
#[derive(Debug, Clone)]
pub struct TaskStatus {
    pub id: u64,
    pub window: i64,
    pub text: String,
    pub mode: Mode,
    /// What happened so far, one line each, oldest first.
    pub steps: Vec<String>,
    /// Since it started; once it has ended, how long it took.
    pub elapsed: Duration,
    /// How it ended. `None` while it runs.
    pub outcome: Option<Outcome>,
}

struct Task {
    status: TaskStatus,
    start: Instant,
    cancel: Arc<AtomicBool>,
}

impl Task {
    fn now(&self) -> TaskStatus {
        let mut status = self.status.clone();
        if status.outcome.is_none() {
            status.elapsed = self.start.elapsed();
        }
        status
    }
}

#[derive(Default)]
struct Tasks {
    last: u64,
    list: VecDeque<Task>,
}

impl Tasks {
    fn running(&self) -> Option<u64> {
        self.list
            .iter()
            .find(|t| t.status.outcome.is_none())
            .map(|t| t.status.id)
    }
}

type Build = dyn Fn() -> Result<Engine, String> + Send + Sync;

/// Asks the user whether a line the safety gate stops may run ("Allow
/// this?"). It runs on the engine's thread, which waits for the answer.
pub type Confirm = dyn Fn(&Ask) -> Answer + Send + Sync;

struct Inner {
    build: Arc<Build>,
    http: Arc<dyn Http>,
    /// Started by the first call that needs it.
    worker: Mutex<Option<Worker>>,
    tasks: Mutex<Tasks>,
    ended: Condvar,
    /// The flags of calls that can be stopped, besides tasks.
    active: Mutex<Vec<Arc<AtomicBool>>>,
    /// Runs that post input hold the per-user acting lock.
    exclusive: bool,
    /// Who answers the gate's questions. Without one, every line that
    /// would ask is denied.
    confirm: Mutex<Option<Arc<Confirm>>>,
}

/// Cheap to clone; every clone is the same service.
#[derive(Clone)]
pub struct Service(Arc<Inner>);

/// A panic on another thread does not make the data behind a lock unusable.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Service {
    /// `build` makes the engine, on the engine's own thread. It runs at the
    /// first call that needs the engine, and again should the engine stop.
    pub fn new(build: impl Fn() -> Result<Engine, String> + Send + Sync + 'static, http: Arc<dyn Http>) -> Service {
        Service::make(build, http, false)
    }

    /// As [`Service::new`], and a run that posts input holds the per-user
    /// acting lock ([`crate::acting`]), so two momodive processes never act
    /// at once. What the real front ends use.
    pub fn exclusive(
        build: impl Fn() -> Result<Engine, String> + Send + Sync + 'static,
        http: Arc<dyn Http>,
    ) -> Service {
        Service::make(build, http, true)
    }

    fn make(
        build: impl Fn() -> Result<Engine, String> + Send + Sync + 'static,
        http: Arc<dyn Http>,
        exclusive: bool,
    ) -> Service {
        Service(Arc::new(Inner {
            build: Arc::new(build),
            http,
            worker: Mutex::default(),
            tasks: Mutex::default(),
            ended: Condvar::new(),
            active: Mutex::default(),
            exclusive,
            confirm: Mutex::default(),
        }))
    }

    /// Who the safety gate asks before a line that needs the user's yes;
    /// `None`: nobody, and such lines are denied (the default).
    pub fn set_confirm(&self, confirm: Option<Arc<Confirm>>) {
        *lock(&self.0.confirm) = confirm;
    }

    /// The gate's way to ask, for one run.
    fn approver(&self) -> impl FnMut(&Ask) -> Answer + Send + 'static {
        let confirm = lock(&self.0.confirm).clone();
        move |ask| confirm.as_ref().map_or(Answer::Unavailable, |f| f(ask))
    }

    /// Windows a person would call windows, topmost first. Like everything
    /// that needs the engine, an error while a task runs.
    pub fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        self.on_engine(|engine| Ok(engine.windows()))
    }

    /// Look at a window.
    pub fn observe(&self, window: i64) -> Result<Observation, String> {
        self.on_engine(move |engine| engine.observe(window))
    }

    /// A part of an observation at full resolution, see [`Engine::zoom`].
    pub fn zoom(&self, observation: u32, rect: [i64; 4]) -> Result<Frame, String> {
        self.on_engine(move |engine| engine.zoom(observation, rect))
    }

    /// Show a minimized window without bringing it to the front.
    pub fn restore(&self, window: i64) -> Result<(), String> {
        self.on_engine(move |engine| engine.restore(window))
    }

    /// Run command lines written against an observation. Setting `cancel`
    /// stops them, as [`Service::stop`] does.
    pub fn act(
        &self,
        observation: u32,
        lines: Vec<String>,
        mode: Option<Mode>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<ActReport, String> {
        let mode = mode.unwrap_or_default();
        let real_input = mode == Mode::Drive && Config::load()?.real_input();
        lock(&self.0.active).push(cancel.clone());
        let flag = cancel.clone();
        let exclusive = self.0.exclusive;
        let mut approve = self.approver();
        let report = self.on_engine(move |engine| {
            // Held until the batch and its settle are over.
            let _acting = if exclusive { acting::hold(mode)? } else { None };
            engine.real_input = real_input;
            let request = ActRequest {
                observation,
                lines: &lines,
                // Freefall's direct commands state no task either.
                purpose: "",
                mode,
                cancel: &flag,
            };
            engine.act(&request, &mut approve)
        });
        lock(&self.0.active).retain(|f| !Arc::ptr_eq(f, cancel));
        report
    }

    /// Ask the decider model about a window as it looks now, without acting.
    pub fn decide(&self, window: i64, questions: &[Question]) -> Result<Vec<Decision>, String> {
        let decider = brain::decider(&Config::load()?, &self.0.http)?;
        let frame = self.on_engine(move |engine| engine.frame(window))?;
        decider.decide(questions, "", vec![frame.jpeg], None)
    }

    /// Whether the user allowed real mouse and keyboard input; the error says
    /// why not.
    pub fn check_mode(&self, mode: Mode) -> Result<(), String> {
        if mode == Mode::Drive && !Config::load()?.real_input() {
            return Err(REAL_INPUT_OFF.into());
        }
        Ok(())
    }

    /// Hand a whole task in one window to the planner model and return its id
    /// at once. The settings are read anew each time. One task at a time.
    pub fn start_task(&self, window: i64, text: String, mode: Option<Mode>) -> Result<u64, String> {
        if text.trim().is_empty() {
            return Err("the task is empty".into());
        }
        self.free()?;
        let mode = mode.unwrap_or_default();
        let config = Config::load()?;
        let models = Models::new(&config, &self.0.http)?;
        let (real_input, max_turns) = (config.real_input(), config.max_turns());
        if mode == Mode::Drive && !real_input {
            return Err(REAL_INPUT_OFF.into());
        }
        // Held for the whole task, model calls included.
        let acting = if self.0.exclusive { acting::hold(mode)? } else { None };
        let worker = self.worker()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let id = self.add_task(window, &text, mode, cancel.clone())?;
        let mut approve = self.approver();
        let running = Running {
            service: self.clone(),
            id,
        };
        worker.call(
            move |engine| {
                let _acting = acting;
                engine.real_input = real_input;
                engine.take_released();
                let task = brain::Task {
                    window,
                    text: &text,
                    mode,
                    cancel: &cancel,
                    max_turns,
                };
                let outcome = brain::run(engine, &models, &task, &mut approve, &mut |step| running.step(step));
                running.end(outcome);
            },
            |()| (),
        )?;
        Ok(id)
    }

    /// Wait up to `wait` for a task to end, then tell how it stands.
    pub fn task_status(&self, id: u64, wait: Duration) -> Result<TaskStatus, String> {
        let running = |t: &mut Tasks| t.list.iter().any(|t| t.status.id == id && t.status.outcome.is_none());
        let (tasks, _) = self
            .0
            .ended
            .wait_timeout_while(lock(&self.0.tasks), wait, running)
            .unwrap_or_else(PoisonError::into_inner);
        let task = tasks.list.iter().find(|t| t.status.id == id);
        task.map(Task::now).ok_or_else(|| format!("there is no task {id}"))
    }

    /// The latest tasks, oldest first.
    pub fn tasks(&self) -> Vec<TaskStatus> {
        lock(&self.0.tasks).list.iter().map(Task::now).collect()
    }

    /// Stop the running task and every other work. They are told at once;
    /// this returns when they have ended, with the keys and buttons the agent
    /// let go of.
    pub fn stop(&self) -> Result<Vec<String>, String> {
        let busy = self.tell_all_to_stop();
        let Some(worker) = self.started() else {
            return Ok(Vec::new());
        };
        ask(&worker, move |engine| {
            let before = engine.take_released();
            engine.release_input();
            let now = engine.take_released();
            // What ended by itself let go of its keys long ago.
            Ok(if busy { [before, now].concat() } else { now })
        })
    }

    /// The user agreed to go on after pressing Esc twice.
    pub fn resume(&self) -> Result<(), String> {
        self.on_engine(|engine| {
            engine.resume();
            Ok(())
        })
    }

    /// The front end closes: stop everything, and leave no key or button
    /// down. Waits a few seconds at most.
    pub fn shut_down(&self) {
        self.tell_all_to_stop();
        let Some(worker) = self.started() else {
            return;
        };
        let (done, ended) = channel();
        let queued = worker.call(
            |engine| {
                engine.release_input();
                engine.idle();
            },
            move |()| {
                let _ = done.send(());
            },
        );
        if queued.is_ok() {
            let _ = ended.recv_timeout(SHUT_DOWN);
        }
    }

    /// Set every flag. Whether anything was running.
    fn tell_all_to_stop(&self) -> bool {
        let tasks = lock(&self.0.tasks);
        let active = lock(&self.0.active);
        let flags = tasks.list.iter().map(|t| &t.cancel).chain(active.iter());
        flags.for_each(|f| f.store(true, Ordering::SeqCst));
        tasks.running().is_some() || !active.is_empty()
    }

    /// The engine is busy for as long as a task runs, and waiting for that
    /// would look like a hang.
    fn free(&self) -> Result<(), String> {
        match lock(&self.0.tasks).running() {
            Some(id) => Err(busy(id)),
            None => Ok(()),
        }
    }

    fn add_task(&self, window: i64, text: &str, mode: Mode, cancel: Arc<AtomicBool>) -> Result<u64, String> {
        let mut tasks = lock(&self.0.tasks);
        // Asked again under the lock: two front-end threads may start at once.
        if let Some(id) = tasks.running() {
            return Err(busy(id));
        }
        tasks.last += 1;
        let id = tasks.last;
        tasks.list.push_back(Task {
            status: TaskStatus {
                id,
                window,
                text: text.into(),
                mode,
                steps: Vec::new(),
                elapsed: Duration::ZERO,
                outcome: None,
            },
            start: Instant::now(),
            cancel,
        });
        if tasks.list.len() > KEEP_TASKS {
            tasks.list.pop_front();
        }
        Ok(id)
    }

    fn change_task(&self, id: u64, change: impl FnOnce(&mut Task)) {
        if let Some(task) = lock(&self.0.tasks).list.iter_mut().find(|t| t.status.id == id) {
            change(task);
        }
    }

    /// The engine's thread, if it runs.
    fn started(&self) -> Option<Worker> {
        lock(&self.0.worker).clone().filter(Worker::alive)
    }

    fn worker(&self) -> Result<Worker, String> {
        let mut worker = lock(&self.0.worker);
        if let Some(w) = worker.as_ref().filter(|w| w.alive()) {
            return Ok(w.clone());
        }
        let build = self.0.build.clone();
        let started = Worker::start(move || build()).map_err(|e| format!("momodive cannot start here: {e}"))?;
        Ok(worker.insert(started).clone())
    }

    fn on_engine<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Engine) -> Result<R, String> + Send + 'static,
    ) -> Result<R, String> {
        self.free()?;
        ask(&self.worker()?, move |engine| {
            engine.take_released();
            work(engine)
        })
    }
}

fn busy(id: u64) -> String {
    format!("task {id} is running; wait until it ends, or stop it")
}

/// Run work on the engine's thread and wait for it.
fn ask<R: Send + 'static>(
    worker: &Worker,
    work: impl FnOnce(&mut Engine) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    let (done, result) = channel();
    worker.call(work, move |r| {
        let _ = done.send(r);
    })?;
    // Dropped without a result: the engine panicked.
    result.recv().unwrap_or_else(|_| Err(ENGINE_STOPPED.into()))
}

/// A task being worked on. However the work ends, the task ends with it.
struct Running {
    service: Service,
    id: u64,
}

impl Running {
    fn step(&self, text: &str) {
        self.service.change_task(self.id, |t| t.status.steps.push(text.into()));
    }

    fn end(&self, outcome: Outcome) {
        self.service.change_task(self.id, |t| {
            if t.status.outcome.is_none() {
                t.status.elapsed = t.start.elapsed();
                t.status.outcome = Some(outcome);
            }
        });
        self.service.0.ended.notify_all();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Changes nothing after a normal end.
        self.end(Outcome {
            status: Status::Error,
            summary: String::new(),
            error: Some(ENGINE_STOPPED.into()),
            verified: None,
            turns: 0,
            commands: 0,
            failed_model: String::new(),
            after: None,
        });
    }
}
