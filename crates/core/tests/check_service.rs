//! The task layer every front end uses ([`momodive_core::Service`]), on fake
//! backends and a fake model server: one task at a time, what the other
//! calls answer while it runs, how soon a stop takes, how many tasks are
//! kept, and that nothing is left held down.
//!
//! The settings come from a file this test writes in the temp folder
//! (`MOMODIVE_CONFIG`) and from `MOMODIVE_*` variables it sets; the model
//! server is a fake [`Http`]: nothing goes to the network.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use momodive_core::backend::{Backends, Input};
use momodive_core::brain::Status;
use momodive_core::fakes::{self, Fakes, State, WINDOW, node};
use momodive_core::model::Http;
use momodive_core::model::config::Url;
use momodive_core::plan::PlannedEvent;
use momodive_core::privacy::{AxNode, Target};
use momodive_core::{Answer, Ask, Engine, Mode, Service, TaskStatus};

const KEY: &str = "fake-key-0123456789abcdef";

/// The tests change the process's environment: one at a time.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    settings("{}", false);
    guard
}

/// Write the settings file and set the planner through the environment.
fn settings(file: &str, real_input: bool) {
    static PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
    let path = PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("momodive-check-service-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.json")
    });
    std::fs::write(path, file).unwrap();
    // SAFETY: every test that reads or writes the environment holds `serial`.
    unsafe {
        std::env::set_var("MOMODIVE_CONFIG", path);
        std::env::set_var("MOMODIVE_PLANNER_BASE_URL", "http://127.0.0.1:9/v1");
        std::env::set_var("MOMODIVE_PLANNER_MODEL", "fake-model");
        std::env::set_var("MOMODIVE_PLANNER_API_KEY", KEY);
        std::env::set_var("MOMODIVE_REAL_INPUT", if real_input { "1" } else { "0" });
        for v in [
            "MOMODIVE_DECIDER_BASE_URL",
            "MOMODIVE_DECIDER_MODEL",
            "MOMODIVE_DECIDER_API_KEY",
        ] {
            std::env::remove_var(v);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Reply {
    /// Holds the connection open without a word, up to ten seconds.
    Hang,
    /// Fails at once, quoting the key as some servers do.
    Fail,
    /// Answers 401 with the key in the body.
    Unauthorized,
    /// Streams `done`.
    Done,
}

struct FakeServer {
    reply: Reply,
    calls: Mutex<u32>,
}

impl Http for FakeServer {
    fn post(
        &self,
        _: &Url,
        headers: &[(&str, String)],
        _: &[u8],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        *self.calls.lock().unwrap() += 1;
        assert!(headers.iter().any(|(_, v)| v.contains(KEY)), "the key goes in a header");
        match self.reply {
            Reply::Hang => {
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err("closed".into())
            }
            Reply::Fail => Err(format!("connection reset; sent Authorization: Bearer {KEY}")),
            Reply::Unauthorized => {
                let body = format!("{{\"error\":{{\"message\":\"Incorrect API key provided: {KEY}\"}}}}");
                on_data(401, body.as_bytes());
                Ok(401)
            }
            Reply::Done => {
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"done \\\"ok\\\"\\n\"}}]}\n\ndata: [DONE]\n\n";
                on_data(200, body.as_bytes());
                Ok(200)
            }
        }
    }
}

/// Wraps the fake input and tells the test what was let go of: the fakes
/// themselves live on the engine's thread.
struct Recorded {
    inner: Fakes,
    released: Arc<Mutex<Vec<String>>>,
}

impl Input for Recorded {
    fn post(&mut self, events: &[PlannedEvent], mode: Mode, target: Target) -> Result<&'static str, String> {
        self.inner.post(events, mode, target)
    }
    fn activate(&mut self, target: Target) -> Result<(), String> {
        self.inner.activate(target)
    }
    fn held(&self) -> Vec<String> {
        self.inner.held()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let names = self.inner.release_all()?;
        self.released.lock().unwrap().extend(names.clone());
        Ok(names)
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let names = self.inner.let_go()?;
        self.released.lock().unwrap().extend(names.clone());
        Ok(names)
    }
}

struct Bench {
    service: Service,
    server: Arc<FakeServer>,
    released: Arc<Mutex<Vec<String>>>,
}

fn tree() -> Vec<AxNode> {
    let mut password = node("field", "Password", [20, 60, 200, 30]);
    password.secure = true;
    vec![AxNode {
        children: vec![
            node("field", "Name", [20, 20, 200, 30]),
            password,
            node("button", "Save", [20, 100, 80, 30]),
        ],
        ..node("window", "Fixture", [0, 0, 1280, 800])
    }]
}

fn bench_with(reply: Reply, change: fn(&mut State)) -> Bench {
    let released = Arc::new(Mutex::new(Vec::new()));
    let log = released.clone();
    let build = move || -> Result<Engine, String> {
        let mut state = State {
            windows: vec![fakes::window()],
            tree: tree(),
            ..Default::default()
        };
        change(&mut state);
        let f = Fakes(Rc::new(RefCell::new(state)));
        let mut engine = Engine::new(Backends {
            capture: Box::new(f.clone()),
            ax: Box::new(f.clone()),
            input: Box::new(Recorded {
                inner: f.clone(),
                released: log.clone(),
            }),
            user: Box::new(f.clone()),
            probe: Box::new(f.clone()),
        });
        engine.set_settle(Duration::ZERO, Duration::ZERO);
        Ok(engine)
    };
    let server = Arc::new(FakeServer {
        reply,
        calls: Mutex::new(0),
    });
    Bench {
        service: Service::new(build, server.clone()),
        server,
        released,
    }
}

fn bench(reply: Reply) -> Bench {
    bench_with(reply, |_| {})
}

fn lines(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| s.to_string()).collect()
}

fn no_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// Until the model has been asked.
fn wait_for_call(b: &Bench) {
    let start = Instant::now();
    while *b.server.calls.lock().unwrap() == 0 {
        assert!(start.elapsed() < Duration::from_secs(5), "the model was never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ended(b: &Bench, id: u64) -> TaskStatus {
    let status = b.service.task_status(id, Duration::from_secs(10)).unwrap();
    assert!(status.outcome.is_some(), "task {id} still runs");
    status
}

#[test]
fn one_task_at_a_time_and_what_the_other_calls_answer_meanwhile() {
    let _env = serial();
    let b = bench(Reply::Hang);
    let id = b.service.start_task(WINDOW, "fill in the form".into(), None).unwrap();
    assert_eq!(id, 1);
    wait_for_call(&b);

    let busy = |r: Result<(), String>, what: &str| {
        let e = r.expect_err(what);
        assert!(e.contains("task 1 is running"), "{what}: {e}");
    };
    busy(
        b.service.start_task(WINDOW, "again".into(), None).map(|_| ()),
        "start_task",
    );
    busy(b.service.windows().map(|_| ()), "windows");
    busy(b.service.observe(WINDOW).map(|_| ()), "observe");
    busy(b.service.restore(WINDOW), "restore");
    busy(b.service.zoom(1, [0, 0, 10, 10]).map(|_| ()), "zoom");
    busy(
        b.service.act(1, lines(&["press #1"]), None, &no_cancel()).map(|_| ()),
        "act",
    );
    busy(b.service.resume(), "resume");

    let start = Instant::now();
    let status = b.service.task_status(id, Duration::from_millis(100)).unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(100),
        "task_status waits while it runs"
    );
    assert!(status.outcome.is_none() && status.elapsed > Duration::ZERO);
    let all = b.service.tasks();
    assert_eq!((all.len(), all[0].id, all[0].outcome.is_none()), (1, id, true));
    assert!(
        b.service
            .task_status(99, Duration::ZERO)
            .unwrap_err()
            .contains("no task 99")
    );

    // The model server never answers: the stop must not wait for it.
    let start = Instant::now();
    b.service.stop().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        start.elapsed()
    );
    let status = ended(&b, id);
    assert_eq!(status.outcome.unwrap().status, Status::Stopped);

    assert!(b.service.windows().is_ok(), "free again");
    assert_eq!(b.service.start_task(WINDOW, "next".into(), None).unwrap(), 2);
    b.service.stop().unwrap();
}

#[test]
fn twenty_tasks_are_kept() {
    let _env = serial();
    let b = bench(Reply::Fail);
    for n in 1..=23u64 {
        let id = b.service.start_task(WINDOW, format!("task {n}"), None).unwrap();
        assert_eq!(id, n);
        assert_eq!(ended(&b, id).outcome.unwrap().status, Status::Error);
    }
    let ids: Vec<u64> = b.service.tasks().iter().map(|t| t.id).collect();
    assert_eq!(ids, (4..=23).collect::<Vec<_>>(), "the newest twenty, oldest first");
    assert!(b.service.task_status(3, Duration::ZERO).is_err());
}

#[test]
fn keys_never_show_in_what_a_task_reports() {
    let _env = serial();
    for reply in [Reply::Fail, Reply::Unauthorized] {
        let b = bench(reply);
        let id = b.service.start_task(WINDOW, "x".into(), None).unwrap();
        let status = ended(&b, id);
        let shown = format!("{status:?} {:?}", b.service.tasks());
        assert!(!shown.contains(KEY), "{shown}");
        let error = status.outcome.unwrap().error.unwrap_or_default();
        assert!(!error.is_empty());
    }
}

#[test]
fn bad_settings_refuse_a_task_without_showing_the_key() {
    let _env = serial();
    let b = bench(Reply::Done);
    // http:// to another computer would send the key unencrypted.
    unsafe { std::env::set_var("MOMODIVE_PLANNER_BASE_URL", "http://10.1.2.3/v1") };
    let e = b.service.start_task(WINDOW, "x".into(), None).unwrap_err();
    assert!(e.contains("unencrypted") && !e.contains(KEY), "{e}");
    // A settings file that is not JSON, holding a key.
    settings(
        &format!("{{\"models\": {{\"planner\": {{\"api_key\": \"{KEY}\" }}"),
        false,
    );
    let e = b.service.start_task(WINDOW, "x".into(), None).unwrap_err();
    assert!(e.contains("not valid JSON") && !e.contains(KEY), "{e}");
    // A key in a field of the wrong type.
    settings(&format!("{{\"real_input\": \"{KEY}\"}}"), false);
    let e = b.service.start_task(WINDOW, "x".into(), None).unwrap_err();
    assert!(!e.contains(KEY), "{e}");
    assert_eq!(*b.server.calls.lock().unwrap(), 0, "nothing was sent");
    assert!(b.service.tasks().is_empty());
    assert!(
        b.service.start_task(WINDOW, "  ".into(), None).is_err(),
        "an empty task"
    );
}

#[test]
fn real_input_needs_the_setting() {
    let _env = serial();
    let b = bench(Reply::Done);
    let e = b.service.start_task(WINDOW, "x".into(), Some(Mode::Drive)).unwrap_err();
    assert!(e.contains("real_input"), "{e}");
    let seen = b.service.observe(WINDOW).unwrap();
    let e = b
        .service
        .act(seen.id, lines(&["click 60 115"]), Some(Mode::Drive), &no_cancel())
        .unwrap_err();
    assert!(e.contains("real_input"), "{e}");
    // The settings file turns it on as well as the environment does.
    unsafe { std::env::remove_var("MOMODIVE_REAL_INPUT") };
    settings("{\"real_input\": true}", true);
    unsafe { std::env::remove_var("MOMODIVE_REAL_INPUT") };
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b
        .service
        .act(seen.id, lines(&["click 60 115"]), Some(Mode::Drive), &no_cancel())
        .unwrap();
    assert!(r.ok(), "{:?}", r.results);
    // Background mode needs nothing.
    settings("{}", false);
    let seen = b.service.observe(WINDOW).unwrap();
    assert!(
        b.service
            .act(seen.id, lines(&["press #2"]), None, &no_cancel())
            .unwrap()
            .ok()
    );
}

#[test]
fn a_stop_ends_running_lines_soon() {
    let _env = serial();
    let b = bench(Reply::Done);
    let seen = b.service.observe(WINDOW).unwrap();
    let service = b.service.clone();
    let acting = std::thread::spawn(move || {
        let start = Instant::now();
        let r = service.act(seen.id, lines(&["wait 5000", "press #2"]), None, &no_cancel());
        (r.map(|r| (r.results[0].outcome.clone(), r.skipped)), start.elapsed())
    });
    std::thread::sleep(Duration::from_millis(200));
    b.service.stop().unwrap();
    let (r, took) = acting.join().unwrap();
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert_eq!(r.unwrap(), (Err("stopped".to_string()), 1));
    // The flag belonged to that call: the next one runs.
    let seen = b.service.observe(WINDOW).unwrap();
    assert!(
        b.service
            .act(seen.id, lines(&["press #2"]), None, &no_cancel())
            .unwrap()
            .ok()
    );
}

#[test]
fn stop_and_closing_let_go_of_held_keys() {
    let _env = serial();
    settings("{}", true);
    let b = bench(Reply::Done);
    assert!(b.service.stop().unwrap().is_empty(), "nothing started yet");
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b
        .service
        .act(seen.id, lines(&["hold shift"]), Some(Mode::Drive), &no_cancel())
        .unwrap();
    assert!(r.ok());
    assert_eq!(b.service.stop().unwrap(), ["shift"]);

    let seen = b.service.observe(WINDOW).unwrap();
    let r = b
        .service
        .act(seen.id, lines(&["hold control"]), Some(Mode::Drive), &no_cancel())
        .unwrap();
    assert!(r.ok());
    b.released.lock().unwrap().clear();
    b.service.shut_down();
    assert_eq!(*b.released.lock().unwrap(), ["control"]);
}

#[test]
fn a_finished_task_releases_what_it_held() {
    let _env = serial();
    let b = bench(Reply::Done);
    let id = b.service.start_task(WINDOW, "x".into(), None).unwrap();
    let status = ended(&b, id);
    // Without a decider the planner's model judges `done`; the fake answers
    // that with `done` again, so the task may end unverified.
    let out = status.outcome.as_ref().unwrap();
    assert!(
        matches!(out.status, Status::Done | Status::Unverified),
        "{:?}",
        out.status
    );
    assert!(b.service.stop().unwrap().is_empty(), "nothing is left held");
}

#[test]
fn a_cancel_flag_set_before_the_call_refuses_it() {
    let _env = serial();
    let b = bench(Reply::Done);
    let seen = b.service.observe(WINDOW).unwrap();
    let cancel = no_cancel();
    cancel.store(true, Ordering::SeqCst);
    let e = b.service.act(seen.id, lines(&["press #2"]), None, &cancel).unwrap_err();
    assert_eq!(e, "stopped");
}

// What Freefall's gate would stop. Its MCP `act` and `run_task` both go
// through the brain's SafetyGate (server/session.py, brain/loop.py); the
// service runs with `Engine::gate` unset.

#[test]
fn a_dangerous_command_typed_into_a_terminal_is_denied() {
    let _env = serial();
    let b = bench_with(Reply::Done, |s| s.windows[0].terminal = true);
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b.service.act(
        seen.id,
        lines(&["click 60 35", "type \"rm -rf /\""]),
        None,
        &no_cancel(),
    );
    assert!(!r.is_ok_and(|r| r.ok()), "the text was typed");
}

#[test]
fn typing_into_a_password_field_is_refused() {
    let _env = serial();
    let b = bench(Reply::Done);
    let seen = b.service.observe(WINDOW).unwrap();
    assert_eq!(seen.password_fields, 1);
    let r = b
        .service
        .act(seen.id, lines(&["click 60 75", "type \"hunter2\""]), None, &no_cancel());
    assert!(!r.is_ok_and(|r| r.ok()), "the password field was filled");
}

#[test]
fn the_window_hosting_the_agent_is_not_acted_on_without_asking() {
    let _env = serial();
    let b = bench_with(Reply::Done, |s| s.windows[0].hosts_agent = true);
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b.service.act(seen.id, lines(&["press #2"]), None, &no_cancel());
    assert!(!r.is_ok_and(|r| r.ok()), "acted in the agent's own window");
}

#[test]
fn a_line_the_gate_stops_runs_only_on_the_users_yes() {
    let _env = serial();
    let b = bench_with(Reply::Done, |s| s.windows[0].hosts_agent = true);
    let seen = b.service.observe(WINDOW).unwrap();
    // Nobody to ask: denied, in Freefall's words, and nothing runs.
    let e = b
        .service
        .act(seen.id, lines(&["press #2"]), None, &no_cancel())
        .unwrap_err();
    assert!(e.starts_with("denied: ") && e.ends_with(" (not confirmed)"), "{e}");

    let asked: Arc<Mutex<Vec<Ask>>> = Arc::default();
    let log = asked.clone();
    b.service.set_confirm(Some(Arc::new(move |ask: &Ask| {
        log.lock().unwrap().push(ask.clone());
        Answer::Yes
    })));
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b
        .service
        .act(seen.id, lines(&["press #2"]), None, &no_cancel())
        .unwrap();
    assert!(r.ok(), "{:?}", r.results);
    assert_eq!(asked.lock().unwrap().len(), 1);

    // A deny rule holds whatever the user would say.
    let seen = b.service.observe(WINDOW).unwrap();
    let r = b
        .service
        .act(
            seen.id,
            lines(&["click 60 35", "type \"rm -rf /\""]),
            None,
            &no_cancel(),
        )
        .unwrap();
    assert_eq!(r.results[1].outcome, Err("denied: dangerous shell text".into()));
}
