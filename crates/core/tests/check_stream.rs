//! The planner's reply, from the bytes of the model server to the lines that
//! run: a stream that breaks, repeats, goes on after `[DONE]`, or holds
//! lines that are wrong or too long must never run a line twice or run half
//! a line. Freefall's reference: `brain/stream_guard.py` and the turn loop in
//! `brain/loop.py` (a stream error ends the turn; a cleanly ended stream runs
//! its last line; plain text chunks carry no offsets, so they pass as they
//! are).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use momodive_core::backend::AxAction;
use momodive_core::brain::{self, Models, Outcome, Status, Task};
use momodive_core::fakes::{self, Fakes, WINDOW, node};
use momodive_core::model::Http;
use momodive_core::model::config::{Config, Role, Url};
use momodive_core::privacy::AxNode;
use momodive_core::{Answer, Mode};

/// One reply per request: the body in pieces, then how the connection ends.
struct Server {
    replies: Mutex<Vec<(Vec<String>, Result<(), String>)>>,
    calls: Mutex<u32>,
    hang: bool,
}

impl Http for Server {
    fn post(
        &self,
        _: &Url,
        _: &[(&str, String)],
        _: &[u8],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        *self.calls.lock().unwrap() += 1;
        if self.hang {
            std::thread::sleep(Duration::from_secs(5));
            return Err("closed".into());
        }
        let (parts, end) = {
            let mut r = self.replies.lock().unwrap();
            if r.is_empty() {
                (vec![sse("done \"nothing more\"\n"), "data: [DONE]\n\n".into()], Ok(()))
            } else {
                r.remove(0)
            }
        };
        for p in parts {
            if !on_data(200, p.as_bytes()) {
                break;
            }
        }
        end.map(|()| 200)
    }
}

/// One SSE event carrying `text`.
fn sse(text: &str) -> String {
    let event = serde_json::json!({"choices": [{"delta": {"content": text}}]});
    format!("data: {event}\n\n")
}

fn form() -> Vec<AxNode> {
    vec![AxNode {
        children: vec![
            node("field", "Name", [20, 20, 200, 30]),
            node("button", "Save", [20, 100, 80, 30]),
        ],
        ..node("window", "Fixture", [0, 0, 1280, 800])
    }]
}

fn run_with(server: Arc<Server>, cancel: &AtomicBool) -> (Outcome, Fakes, Vec<String>) {
    let env = [
        ("MOMODIVE_PLANNER_BASE_URL", "http://127.0.0.1:9/v1"),
        ("MOMODIVE_PLANNER_MODEL", "fake-model"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()));
    let config = Config::parse("", env).unwrap();
    assert!(config.model(Role::Decider).unwrap().is_none());
    let http: Arc<dyn Http> = server;
    let models = Models::new(&config, &http).unwrap();
    let (mut engine, f) = fakes::engine(form());
    engine.set_settle(Duration::ZERO, Duration::ZERO);
    let task = Task {
        window: WINDOW,
        text: "Save it",
        mode: Mode::Background,
        cancel,
        max_turns: Some(2),
    };
    let mut steps = Vec::new();
    let out = brain::run(&mut engine, &models, &task, &mut |_| Answer::No, &mut |s| {
        steps.push(s.to_string())
    });
    (out, f, steps)
}

fn run(replies: Vec<(Vec<String>, Result<(), String>)>) -> (Outcome, Fakes, Vec<String>, u32) {
    let server = Arc::new(Server {
        replies: Mutex::new(replies),
        calls: Mutex::new(0),
        hang: false,
    });
    let (out, f, steps) = run_with(server.clone(), &AtomicBool::new(false));
    let calls = *server.calls.lock().unwrap();
    (out, f, steps, calls)
}

fn presses(f: &Fakes) -> usize {
    f.0.borrow().acted.iter().filter(|(_, a)| *a == AxAction::Press).count()
}

#[test]
fn a_line_cut_off_by_a_broken_connection_never_runs() {
    let parts = vec![sse("press #2\n"), sse("press #"), sse("1")];
    let (out, f, _, calls) = run(vec![(parts, Err("connection reset".into()))]);
    assert_eq!(out.status, Status::Error, "{:?}", out.error);
    assert!(out.error.as_deref().unwrap_or_default().contains("connection reset"));
    assert_eq!(calls, 1, "the turn is not asked again");
    let acted = &f.0.borrow().acted;
    assert_eq!(acted.len(), 1, "only the whole line ran: {acted:?}");
    assert_eq!(acted[0].0, "Save");
}

#[test]
fn a_cleanly_ended_reply_runs_its_last_line_once() {
    // No final line break and no [DONE]: Freefall flushes the last line.
    let parts = vec![sse("press #2\npress #2")];
    let (out, f, _, _) = run(vec![(parts, Ok(()))]);
    assert_eq!(presses(&f), 2, "{out:?}");
}

#[test]
fn nothing_after_done_runs() {
    let parts = vec![
        sse("press #2\n"),
        "data: [DONE]\n\n".into(),
        sse("press #2\n"),
        sse("press #2\n"),
    ];
    let (_, f, _, _) = run(vec![(parts, Ok(()))]);
    assert_eq!(presses(&f), 1);
}

#[test]
fn a_line_split_across_many_events_runs_once() {
    let text = "press #2\n";
    let parts: Vec<String> = text.chars().map(|c| sse(&c.to_string())).collect();
    // The bytes of the stream cut at odd places too.
    let joined: String = parts.concat();
    let bytes: Vec<String> = joined
        .as_bytes()
        .chunks(5)
        .map(|c| String::from_utf8(c.to_vec()).unwrap())
        .collect();
    let (_, f, _, _) = run(vec![(bytes, Ok(()))]);
    assert_eq!(presses(&f), 1);
}

#[test]
fn broken_events_and_bad_lines_run_nothing() {
    let long = format!("type #1 \"{}\"\n", "x".repeat(5_000));
    let parts = vec![
        "data: {\"choices\": [{\"delta\": {\"content\": \"press #2\\n\"\n\n".into(), // cut-off JSON
        "data: not json\n\n".into(),
        sse("click 99999 99999\n"),
        sse("type #1 \"unterminated\n"),
        sse(&long),
        sse("press nosuchkey\n"),
        // Refused when it runs: the turn ends here.
        sse("press #77\n"),
    ];
    let (_, f, steps, _) = run(vec![(parts, Ok(()))]);
    let s = f.0.borrow();
    assert!(
        s.acted.is_empty() && s.posted.is_empty(),
        "{:?} {:?} {steps:?}",
        s.acted,
        s.posted
    );
    // Each bad line is refused, whether by the parser or when it runs.
    let refused = |l: &str| {
        steps
            .iter()
            .any(|s| s.contains(l) && (s.contains("rejected") || s.contains("failed")))
    };
    for l in ["click 99999 99999", "unterminated", "nosuchkey", "press #77"] {
        assert!(refused(l), "{l}: {steps:?}");
    }
}

#[test]
fn an_error_event_in_the_stream_ends_the_turn_after_the_lines_before_it() {
    let parts = vec![
        sse("press #2\n"),
        "data: {\"error\": {\"message\": \"overloaded\"}}\n\n".into(),
        sse("press #2\n"),
    ];
    let (out, f, _, _) = run(vec![(parts, Ok(()))]);
    assert_eq!(out.status, Status::Error);
    assert!(out.error.unwrap().contains("overloaded"));
    assert_eq!(presses(&f), 1);
}

#[test]
fn a_stop_does_not_wait_for_a_silent_server() {
    let server = Arc::new(Server {
        replies: Mutex::new(Vec::new()),
        calls: Mutex::new(0),
        hang: true,
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        flag.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    let (out, f, _) = run_with(server, &cancel);
    assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
    assert_eq!(out.status, Status::Stopped);
    assert!(f.0.borrow().acted.is_empty());
}
