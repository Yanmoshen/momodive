//! The engine end to end, on fake backends.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use momodive_core::backend::AxAction;
use momodive_core::fakes::{self, Fakes, WINDOW, node};
use momodive_core::privacy::AxNode;
use momodive_core::safety::{UserEvent, UserEventKind};
use momodive_core::{ActReport, ActRequest, Answer, Ask, Engine, Guard, Mode};

fn form() -> Vec<AxNode> {
    vec![AxNode {
        children: vec![
            node("field", "Name", [20, 20, 200, 30]),
            node("button", "Save", [20, 100, 80, 30]),
            node("button", "Send", [120, 100, 80, 30]),
        ],
        ..node("window", "Fixture", [0, 0, 1280, 800])
    }]
}

struct Bench {
    engine: Engine,
    fakes: Fakes,
    asked: Vec<Ask>,
    answer: Answer,
    cancel: AtomicBool,
}

impl Bench {
    fn new(tree: Vec<AxNode>) -> Bench {
        let (mut engine, fakes) = fakes::engine(tree);
        engine.set_settle(Duration::ZERO, Duration::ZERO);
        engine.real_input = true;
        engine.gate = Some(Guard::default());
        Bench {
            engine,
            fakes,
            asked: Vec::new(),
            answer: Answer::Yes,
            cancel: AtomicBool::new(false),
        }
    }

    fn see(&mut self) -> u32 {
        self.engine.observe(WINDOW).unwrap().id
    }

    fn act_on(&mut self, observation: u32, lines: &[&str], purpose: &str, mode: Mode) -> Result<ActReport, String> {
        let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let req = ActRequest {
            observation,
            lines: &lines,
            purpose,
            mode,
            cancel: &self.cancel,
        };
        let (asked, answer) = (&mut self.asked, self.answer);
        self.engine.act(&req, &mut |a| {
            asked.push(a.clone());
            answer
        })
    }

    /// Look, then run lines in the background.
    fn act(&mut self, lines: &[&str]) -> ActReport {
        let id = self.see();
        self.act_on(id, lines, "Fill in the form", Mode::Background).unwrap()
    }

    fn posted(&self) -> Vec<String> {
        self.fakes
            .0
            .borrow()
            .posted
            .iter()
            .map(|(_, e)| e.to_string())
            .collect()
    }
}

fn error(r: &ActReport) -> &str {
    r.results.last().unwrap().outcome.as_ref().unwrap_err()
}

#[test]
fn observe_then_act_then_see_the_result() {
    let mut b = Bench::new(form());
    let seen = b.engine.observe(WINDOW).unwrap();
    assert_eq!((seen.width, seen.height), (1280, 800));
    let names: Vec<_> = seen.elements.iter().map(|e| e.describe()).collect();
    assert_eq!(names, [r#"field "Name""#, r#"button "Save""#, r#"button "Send""#]);

    let r = b
        .act_on(
            seen.id,
            &[r#"type #1 "Ada""#, "press #2", "click 60 115"],
            "Save the form",
            Mode::Background,
        )
        .unwrap();
    assert!(r.ok(), "{:?}", r.results);
    assert_eq!(r.results[1].outcome.as_deref(), Ok(r#"pressed: button "Save""#));
    let after = r.after.unwrap();
    assert!(after.id > seen.id, "a new observation to act on");
    assert_eq!(
        b.fakes.0.borrow().acted,
        [
            ("Name".to_string(), AxAction::Insert("Ada".into())),
            ("Save".to_string(), AxAction::Press)
        ]
    );
    // Frame pixels map into the window, half size, at 100,50.
    assert_eq!(
        b.posted(),
        ["mouse_move 130.2 107.8", "mouse_down left", "mouse_up left"]
    );
    assert!(b.asked.is_empty());
}

#[test]
fn nothing_runs_when_one_line_does_not_parse() {
    let mut b = Bench::new(form());
    let id = b.see();
    let e = b
        .act_on(id, &["press #2", "clik 5 5"], "", Mode::Background)
        .unwrap_err();
    assert!(e.contains("command 2") && e.contains("nothing was run"), "{e}");
    assert!(b.fakes.0.borrow().acted.is_empty());
    assert!(b.act_on(id, &[], "", Mode::Background).is_err());
    assert!(b.act_on(id, &["wait 0"; 21], "", Mode::Background).is_err());
}

#[test]
fn a_failed_line_stops_the_batch() {
    let mut b = Bench::new(form());
    let r = b.act(&["press #2", "press #99", "press #2"]);
    assert!(!r.ok());
    assert_eq!((r.results.len(), r.skipped), (2, 1));
    assert!(error(&r).contains("no element #99"));
    assert_eq!(b.fakes.0.borrow().acted.len(), 1);
    assert!(r.after.is_ok(), "the caller still sees where things stand");
}

#[test]
fn without_the_gate_nothing_asks() {
    let mut b = Bench::new(form());
    b.engine.gate = None;
    b.answer = Answer::No;
    assert!(b.act(&["press #3", "click 130 110"]).ok());
    assert!(b.asked.is_empty());
}

#[test]
fn risky_lines_ask_and_no_or_nobody_means_no() {
    let mut b = Bench::new(form());
    assert!(b.act(&["press #3"]).ok());
    let ask = &b.asked[0];
    assert_eq!(ask.window, "fixture - Fixture");
    assert_eq!(ask.action, r#"press button "Send""#);
    assert_eq!(ask.purpose, "Fill in the form");

    // As Freefall's gate: a no, or nobody to ask, is not confirmed.
    b.answer = Answer::No;
    let r = b.act(&["press #3"]);
    assert_eq!(error(&r), r#"denied: the target is button "Send" (not confirmed)"#);
    b.answer = Answer::Unavailable;
    let r = b.act(&["click 130 110"]);
    assert!(error(&r).starts_with("denied: ") && error(&r).ends_with(" (not confirmed)"));
    assert_eq!(b.fakes.0.borrow().acted.len(), 1);
    assert!(b.posted().is_empty());

    let r = b.act(&[r#"type "rm -rf /""#]);
    assert_eq!(error(&r), "denied: dangerous shell text");
}

#[test]
fn old_observations_and_moved_windows_are_refused() {
    let mut b = Bench::new(form());
    let old = b.see();
    let new = b.see();
    let e = b.act_on(old, &["press #2"], "", Mode::Background).unwrap_err();
    assert!(e.contains(&format!("latest one of this window is {new}")), "{e}");
    assert!(b.act_on(999, &["press #2"], "", Mode::Background).is_err());

    b.fakes.0.borrow_mut().windows[0].rect[0] += 30.0;
    let r = b.act_on(new, &["click 60 115"], "", Mode::Background).unwrap();
    assert!(error(&r).contains("moved"));

    // Another app took over the handle.
    let id = b.see();
    b.fakes.0.borrow_mut().windows[0].owner.pid = 7;
    let e = b.act_on(id, &["press #2"], "", Mode::Background).unwrap_err();
    assert!(e.contains("another app"), "{e}");
}

#[test]
fn an_element_must_still_be_the_same_one() {
    let mut b = Bench::new(form());
    let id = b.see();
    // "Save" became "Send" in the same place: the id alone is not enough.
    b.fakes.0.borrow_mut().tree[0].children[1].title = Some("Send".into());
    let r = b.act_on(id, &["press #2"], "", Mode::Background).unwrap();
    assert!(error(&r).contains("gone or has moved"));
    b.fakes.0.borrow_mut().tree[0].children[1].enabled = false;
    let seen = b.engine.observe(WINDOW).unwrap();
    let n = seen.elements.iter().find(|e| !e.enabled).unwrap().n;
    b.answer = Answer::Yes;
    let r = b
        .act_on(seen.id, &[&format!("press #{n}")], "", Mode::Background)
        .unwrap();
    assert!(error(&r).contains("disabled"));
    assert!(b.fakes.0.borrow().acted.is_empty());
}

#[test]
fn password_fields_ask_by_point_and_by_focus() {
    let mut tree = form();
    let mut password = node("field", "Password", [20, 60, 200, 30]);
    password.secure = true;
    tree[0].children.push(password);
    let mut b = Bench::new(tree);
    let seen = b.engine.observe(WINDOW).unwrap();
    assert_eq!(seen.password_fields, 1);
    assert!(seen.elements.iter().all(|e| e.name() != "Password"));

    b.act(&["click 30 70", "type hunter2"]);
    assert_eq!(b.asked.len(), 2, "the click and the typing after it");
    // Nothing says where the keys go, and a password field is on screen.
    let mut tree = form();
    let mut password = node("field", "", [20, 60, 200, 30]);
    password.secure = true;
    tree[0].children.push(password);
    let mut b = Bench::new(tree);
    b.act(&["type hunter2"]);
    assert_eq!(b.asked.len(), 1);
    b.act(&[r#"type #1 "Ada""#, "type Lovelace"]);
    assert_eq!(b.asked.len(), 1, "the focus is known to be the name field");
}

#[test]
fn return_is_judged_by_the_focus_and_the_purpose() {
    let mut b = Bench::new(form());
    b.act(&["press enter"]);
    assert_eq!(b.asked.len(), 1, "unknown focus");
    b.act(&[r#"type #1 "weather""#, "press enter"]);
    assert_eq!(b.asked.len(), 1, "a known field and a harmless purpose");
    let id = b.see();
    b.act_on(
        id,
        &[r#"type #1 "hi""#, "press enter"],
        "Reply to Bob",
        Mode::Background,
    )
    .unwrap();
    assert_eq!(b.asked.len(), 2);
    b.act(&["press tab", "press enter"]);
    assert_eq!(b.asked.len(), 3, "Tab moved the focus");
}

#[test]
fn a_dialogs_ok_button_asks() {
    let mut b = Bench::new(form());
    b.fakes.0.borrow_mut().next_tree = Some(vec![AxNode {
        dialog: true,
        children: vec![
            node("text", "Delete 3 files?", [10, 10, 200, 20]),
            node("button", "OK", [10, 40, 80, 30]),
            node("button", "Cancel", [100, 40, 80, 30]),
        ],
        ..node("window", "Confirm", [0, 0, 400, 200])
    }]);
    let after = b.act(&["press #2"]).after.unwrap();
    assert_eq!(after.elements[0].name(), "OK");
    b.act(&["press #2"]);
    assert!(b.asked.is_empty(), "Cancel backs out");
    b.act(&["press #1"]);
    assert_eq!(b.asked.len(), 1);
}

#[test]
fn real_input_has_to_be_turned_on() {
    let mut b = Bench::new(form());
    b.engine.real_input = false;
    let id = b.see();
    let e = b.act_on(id, &["click 60 115"], "", Mode::Drive).unwrap_err();
    assert!(e.contains("real_input"), "{e}");
    assert_eq!(b.fakes.0.borrow().activated, 0);

    b.engine.real_input = true;
    assert!(b.act_on(id, &["click 60 115"], "", Mode::Drive).unwrap().ok());
    assert_eq!(b.fakes.0.borrow().activated, 1);
}

#[test]
fn the_window_the_agent_runs_in_needs_permission() {
    let mut b = Bench::new(form());
    b.fakes.0.borrow_mut().windows[0].hosts_agent = true;
    b.answer = Answer::No;
    let id = b.see();
    assert!(b.act_on(id, &["press #2"], "", Mode::Background).is_err());
    b.answer = Answer::Yes;
    assert!(b.act_on(id, &["press #2"], "", Mode::Background).unwrap().ok());
    assert_eq!(b.asked.len(), 2);
}

#[test]
fn a_dry_run_posts_nothing_and_says_what_would_ask() {
    let mut b = Bench::new(form());
    let id = b.see();
    let r = b
        .act_on(
            id,
            &["press #2", "click 60 115", "press #3", "release all"],
            "",
            Mode::DryRun,
        )
        .unwrap();
    assert!(r.ok(), "{:?}", r.results);
    assert!(r.results[2].outcome.as_ref().unwrap().contains("would ask first"));
    assert!(b.asked.is_empty() && b.posted().is_empty());
    assert!(b.fakes.0.borrow().acted.is_empty() && !b.fakes.0.borrow().watching);
}

fn user(kind: UserEventKind, t: f64) -> UserEvent {
    UserEvent { kind, tag: 0, t }
}

#[test]
fn esc_twice_stops_until_the_user_says_go_on() {
    let mut b = Bench::new(form());
    let esc = UserEventKind::KeyDown { escape: true };
    b.fakes.0.borrow_mut().next_user = vec![user(esc, 1.0), user(esc, 1.3)];
    let r = b.act(&["press #2", "press #2"]);
    assert!(error(&r).contains("Esc twice"));
    assert_eq!(b.fakes.0.borrow().acted.len(), 1);

    let id = b.see();
    assert!(b.act_on(id, &["press #2"], "", Mode::Background).is_err());
    b.engine.resume();
    assert!(b.act(&["press #2"]).ok());
}

#[test]
fn user_input_interrupts_real_input_but_not_background_work() {
    let mut b = Bench::new(form());
    b.fakes.0.borrow_mut().next_user = vec![user(UserEventKind::MouseDown, 1.0)];
    assert!(b.act(&["press #2", "press #2"]).ok(), "the user works elsewhere");
    b.fakes.0.borrow_mut().user = vec![user(UserEventKind::MouseDown, 2.0)];
    let id = b.see();
    let r = b.act_on(id, &["click 60 115"], "", Mode::Drive).unwrap();
    assert!(r.ok(), "what the user did before the batch does not count");
    b.fakes.0.borrow_mut().next_user = vec![user(UserEventKind::MouseDown, 3.0)];
    let id = b.see();
    let r = b
        .act_on(id, &["click 60 115", "click 60 115"], "", Mode::Drive)
        .unwrap();
    assert!(error(&r).contains("the user is using"));
}

#[test]
fn held_input_is_let_go_when_a_batch_fails_or_is_cancelled() {
    let mut b = Bench::new(form());
    let id = b.see();
    let r = b
        .act_on(
            id,
            &["move 60 115", "hold mouse", "move 70 300", "press #99"],
            "",
            Mode::Drive,
        )
        .unwrap();
    assert!(!r.ok());
    assert_eq!(b.fakes.0.borrow().released, [["mouse_left"]]);
    // It goes back to where it went down before letting go.
    let posted = b.posted();
    assert_eq!(posted[posted.len() - 2..], ["mouse_move 130.2 107.8", "mouse_up left"]);

    b.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    let id = b.see();
    let e = b.act_on(id, &["press #2"], "", Mode::Background).unwrap_err();
    assert_eq!(e, "stopped");
}

#[test]
fn a_post_cut_short_lets_go() {
    let mut b = Bench::new(form());
    b.fakes.0.borrow_mut().fail_after = Some(2);
    let r = b.act(&["click 60 115"]);
    assert!(error(&r).contains("blocked"));
    assert!(b.fakes.0.borrow().held.is_empty());
}

#[test]
fn minimized_closed_and_dead_windows() {
    let mut b = Bench::new(form());
    {
        let mut s = b.fakes.0.borrow_mut();
        s.windows[0].minimized = true;
        s.windows[0].on_screen = false;
    }
    assert!(b.engine.observe(WINDOW).unwrap_err().contains("minimized"));
    b.engine.restore(WINDOW).unwrap();
    assert!(b.engine.observe(WINDOW).is_ok());
    assert!(b.engine.observe(77).unwrap_err().contains("list_windows"));
    b.fakes.0.borrow_mut().dead = true;
    assert!(b.engine.observe(WINDOW).unwrap_err().contains("exited"));
}

#[test]
fn only_real_windows_are_listed_and_idling_stops_watching() {
    let mut b = Bench::new(form());
    let mut tooltip = fakes::window();
    tooltip.id = 11;
    tooltip.listed = false;
    b.fakes.0.borrow_mut().windows.push(tooltip);
    assert_eq!(b.engine.windows().iter().map(|w| w.id).collect::<Vec<_>>(), [WINDOW]);
    b.act(&["press #2"]);
    assert!(b.fakes.0.borrow().watching);
    b.engine.idle();
    assert!(!b.fakes.0.borrow().watching);
}
