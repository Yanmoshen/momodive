//! The user's ways to stop the agent, on fake backends: Esc twice, taking
//! the mouse, a stop from outside, and what is let go of afterwards.
//! Freefall's behaviour is the reference (`clients/core/src/session.rs`,
//! `on_user_event`, and `clients/windows/src/lib.rs`, which does not run
//! without its input monitor).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use momodive_core::backend::{Backends, UserInput};
use momodive_core::fakes::{self, Fakes, State, WINDOW, node};
use momodive_core::privacy::AxNode;
use momodive_core::safety::{UserEvent, UserEventKind};
use momodive_core::{ActReport, ActRequest, Answer, Engine, Mode};

fn form() -> Vec<AxNode> {
    vec![AxNode {
        children: vec![
            node("field", "Name", [20, 20, 200, 30]),
            node("button", "Save", [20, 100, 80, 30]),
        ],
        ..node("window", "Fixture", [0, 0, 1280, 800])
    }]
}

fn ready(mut engine: Engine) -> Engine {
    engine.set_settle(Duration::ZERO, Duration::ZERO);
    engine.real_input = true;
    engine
}

fn bench() -> (Engine, Fakes) {
    let (engine, fakes) = fakes::engine(form());
    (ready(engine), fakes)
}

fn act(engine: &mut Engine, lines: &[&str], mode: Mode, cancel: &AtomicBool) -> Result<ActReport, String> {
    let id = engine.observe(WINDOW)?.id;
    let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let req = ActRequest {
        observation: id,
        lines: &lines,
        purpose: "",
        mode,
        cancel,
    };
    engine.act(&req, &mut |_| Answer::Unavailable)
}

fn esc(t: f64) -> UserEvent {
    UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    }
}

/// An input monitor that cannot be installed (hooks refused, say).
struct NoMonitor;

impl UserInput for NoMonitor {
    fn start(&mut self) -> Result<(), String> {
        Err("monitor: cannot install the low-level hooks".into())
    }
    fn stop(&mut self) {}
    fn drain(&mut self) -> Vec<UserEvent> {
        Vec::new()
    }
}

fn without_monitor() -> (Engine, Fakes) {
    let f = Fakes(Rc::new(RefCell::new(State {
        windows: vec![fakes::window()],
        tree: form(),
        ..Default::default()
    })));
    let engine = Engine::new(Backends {
        capture: Box::new(f.clone()),
        ax: Box::new(f.clone()),
        input: Box::new(f.clone()),
        user: Box::new(NoMonitor),
        probe: Box::new(f.clone()),
    });
    (ready(engine), f)
}

#[test]
fn without_the_monitor_real_input_is_refused_and_a_dry_run_still_works() {
    let (mut engine, f) = without_monitor();
    let cancel = AtomicBool::new(false);
    let e = act(&mut engine, &["click 60 115"], Mode::Drive, &cancel).unwrap_err();
    assert!(e.contains("Esc monitor"), "{e}");
    let r = act(&mut engine, &["press #2"], Mode::DryRun, &cancel).unwrap();
    assert!(r.ok(), "{:?}", r.results);
    assert!(f.0.borrow().posted.is_empty() && f.0.borrow().acted.is_empty());
}

#[test]
fn without_the_monitor_background_work_is_refused_too() {
    let (mut engine, f) = without_monitor();
    let cancel = AtomicBool::new(false);
    let r = act(&mut engine, &["press #2"], Mode::Background, &cancel);
    assert!(r.is_err(), "ran without a way for the user to stop it");
    assert!(f.0.borrow().acted.is_empty());
}

#[test]
fn esc_twice_during_a_batch_stops_it_and_lets_go() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    f.0.borrow_mut().next_user = vec![esc(1.0), esc(1.2)];
    let r = act(&mut engine, &["hold shift", "press a", "press b"], Mode::Drive, &cancel).unwrap();
    let last = r.results.last().unwrap().outcome.as_ref().unwrap_err();
    assert!(last.contains("Esc twice"), "{last}");
    assert_eq!(r.results.len(), 2, "nothing after the stop runs");
    let s = f.0.borrow();
    assert!(s.held.names().is_empty(), "still held: {:?}", s.held.names());
    assert_eq!(s.released, [["shift"]]);
}

#[test]
fn esc_once_does_not_stop_background_work() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    f.0.borrow_mut().next_user = vec![esc(1.0)];
    let r = act(&mut engine, &["press #2", "press #2"], Mode::Background, &cancel).unwrap();
    assert!(r.ok(), "{:?}", r.results);
    // Two seconds later is not "twice".
    f.0.borrow_mut().next_user = vec![esc(3.0)];
    assert!(
        act(&mut engine, &["press #2", "press #2"], Mode::Background, &cancel)
            .unwrap()
            .ok()
    );
}

#[test]
fn esc_twice_between_batches_lets_go_of_what_the_agent_holds() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    assert!(
        act(&mut engine, &["move 60 115", "hold mouse"], Mode::Drive, &cancel)
            .unwrap()
            .ok()
    );
    assert_eq!(f.0.borrow().held.names(), ["mouse_left"]);
    // The user presses Esc twice while the agent thinks.
    f.0.borrow_mut().user = vec![esc(5.0), esc(5.3)];
    let e = act(&mut engine, &["release mouse"], Mode::Drive, &cancel).unwrap_err();
    assert!(e.contains("Esc twice"), "{e}");
    // Freefall's on_user_event lets go at once on KillAll.
    assert!(
        f.0.borrow().held.names().is_empty(),
        "still held: {:?}",
        f.0.borrow().held.names()
    );
}

#[test]
fn idling_never_leaves_a_key_down_without_the_monitor() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    assert!(act(&mut engine, &["hold shift"], Mode::Drive, &cancel).unwrap().ok());
    engine.idle();
    let s = f.0.borrow();
    assert!(
        s.watching || s.held.names().is_empty(),
        "shift is down and Esc twice can no longer be seen"
    );
}

#[test]
fn the_users_mouse_interrupts_real_input_and_lets_go() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    let mouse = |t| UserEvent {
        kind: UserEventKind::MouseDown,
        tag: 0,
        t,
    };
    f.0.borrow_mut().next_user = vec![mouse(1.0)];
    let r = act(&mut engine, &["hold shift", "press a"], Mode::Drive, &cancel).unwrap();
    let e = r.results.last().unwrap().outcome.as_ref().unwrap_err();
    assert!(e.starts_with("interrupted"), "{e}");
    assert!(f.0.borrow().held.names().is_empty());
    // Not a stop: the next batch runs.
    assert!(act(&mut engine, &["press a"], Mode::Drive, &cancel).unwrap().ok());
}

#[test]
fn the_agents_own_input_never_counts_as_the_users() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    let ours = |kind, t| UserEvent {
        kind,
        tag: momodive_core::safety::EVENT_TAG,
        t,
    };
    f.0.borrow_mut().next_user = vec![
        ours(UserEventKind::KeyDown { escape: true }, 1.0),
        ours(UserEventKind::KeyDown { escape: true }, 1.1),
        ours(UserEventKind::MouseDown, 1.2),
    ];
    let r = act(
        &mut engine,
        &["press escape", "press escape", "press a"],
        Mode::Drive,
        &cancel,
    )
    .unwrap();
    assert!(r.ok(), "{:?}", r.results);
}

#[test]
fn a_stop_from_another_thread_ends_a_long_wait_soon_and_lets_go() {
    let (mut engine, f) = bench();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        flag.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    let r = act(
        &mut engine,
        &["hold shift", "wait 5000", "press a"],
        Mode::Drive,
        &cancel,
    )
    .unwrap();
    stopper.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
    assert_eq!(r.results[1].outcome, Err("stopped".into()));
    assert_eq!(r.skipped, 1);
    assert!(f.0.borrow().held.names().is_empty());
}

#[test]
fn a_stopped_batch_returns_without_waiting_for_the_window_to_settle() {
    let (mut engine, _f) = bench();
    // A window that never stops changing would keep a settle going this long.
    engine.set_settle(Duration::from_millis(1500), Duration::from_millis(1500));
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    let r = act(&mut engine, &["wait 5000", "press a"], Mode::Background, &cancel).unwrap();
    stopper.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(600),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(r.results[0].outcome, Err("stopped".into()));
    assert!(r.after.is_ok(), "the window is still shown: {:?}", r.after.err());
}

#[test]
fn dropping_the_engine_lets_go_of_everything() {
    let (mut engine, f) = bench();
    let cancel = AtomicBool::new(false);
    assert!(
        act(&mut engine, &["hold control", "hold shift"], Mode::Drive, &cancel)
            .unwrap()
            .ok()
    );
    drop(engine);
    let s = f.0.borrow();
    assert!(s.held.names().is_empty());
    assert_eq!(s.released.len(), 1);
}

#[test]
fn real_input_is_off_until_it_is_turned_on() {
    let (engine, f) = fakes::engine(form());
    let mut engine = engine;
    engine.set_settle(Duration::ZERO, Duration::ZERO);
    assert!(!engine.real_input, "off by default");
    let cancel = AtomicBool::new(false);
    for lines in [&["click 60 115"][..], &["press #2"], &["type \"x\""]] {
        let e = act(&mut engine, lines, Mode::Drive, &cancel).unwrap_err();
        assert!(e.contains("real_input"), "{e}");
    }
    let s = f.0.borrow();
    assert!(s.posted.is_empty() && s.acted.is_empty() && s.activated == 0 && !s.watching);
}

#[test]
fn password_fields_are_neither_listed_nor_reachable_by_number() {
    let mut password = node("field", "Password", [20, 60, 200, 30]);
    password.secure = true;
    password.value = Some("hunter2".into());
    password.children.push(node("text", "hunter2", [22, 62, 50, 20]));
    let tree = vec![AxNode {
        children: vec![node("field", "Name", [20, 20, 200, 30]), password],
        ..node("window", "Fixture", [0, 0, 1280, 800])
    }];
    let (engine, f) = fakes::engine(tree);
    let mut engine = ready(engine);
    let seen = engine.observe(WINDOW).unwrap();
    assert_eq!(seen.password_fields, 1);
    let listed = format!("{:?} {}", seen.elements, seen.state_text());
    assert!(!listed.contains("hunter2") && !listed.contains("Password"), "{listed}");
    let cancel = AtomicBool::new(false);
    let n = seen.elements.len() + 1;
    let r = act(&mut engine, &[&format!("set #{n} \"x\"")], Mode::Background, &cancel).unwrap();
    assert!(!r.ok());
    assert!(f.0.borrow().acted.is_empty());
}
