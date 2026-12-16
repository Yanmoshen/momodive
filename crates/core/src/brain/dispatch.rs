//! What a parsed planner line means for momodive's engine, and what a refused
//! line means for the task. Follows Freefall's `server/dispatch.py` and the
//! line rules of `brain/loop.py`.
//!
//! The planner's lines are parsed by `momodive_lines` (Freefall's own parser);
//! the engine runs [`Line`]s. A line the engine refuses comes back as an error
//! whose code is the part before the first colon: the engine adds an
//! explanation after it, so only that part is matched.

use std::collections::BTreeMap;

use momodive_lines::commands::{Command, Elements};
use serde_json::{Value, json};

use crate::engine::Observation;
use crate::lines::{Button, Line};
use crate::types::Mode;

/// Verbs that change something (Freefall's `MUTATING`).
pub const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy", "el_press", "el_type", "el_focus",
];

pub fn mutating(verb: &str) -> bool {
    MUTATING.contains(&verb)
}

/// Refusals in a row before the task stops.
pub const MAX_RECOVERIES: u32 = 2;

/// Engine refusals the planner can work around. Nothing was sent for any of
/// them, so another turn is safe. A safety denial, a failed post or anything
/// unknown still stops the task, and so does every refusal in Drive mode,
/// where the real pointer and keyboard are in play.
///
/// Freefall's codes for `open` and for other apps never come up here
/// (momodive has no `open` and works in one window); the Windows engine's own
/// codes for the same situations take their place.
const RECOVERY_HINTS: &[(&str, &str)] = &[
    (
        "element_disabled",
        "that element is disabled right now. Look at the screenshot for what must happen first.",
    ),
    (
        "background_focus",
        "focusing that element would bring its window to the front, which Background mode never does. Click it by \
         its position, or type into it with type #N; if it really needs focus, say so with say and ask the user to \
         switch to Drive mode.",
    ),
    (
        "off_target_window",
        "that point is not on the window you are working in. Use a point inside the window or the elements listed \
         this turn.",
    ),
    (
        "no_press_action",
        "that element cannot be pressed without the pointer. Click it at its place in the screenshot.",
    ),
    (
        "no_text_input",
        "that element takes no text this way. Click it at its place in the screenshot, then type \"text\".",
    ),
    (
        "bad_command",
        "momodive cannot run that line in this mode. Do it another way.",
    ),
];

/// The part of an engine error before the colon.
pub fn code(error: &str) -> &str {
    error.split(':').next().unwrap_or_default().trim()
}

/// The planner hint for an engine refusal it may recover from, else None.
pub fn recoverable(error: &str, mode: Mode) -> Option<&'static str> {
    if !matches!(mode, Mode::Background | Mode::DryRun) {
        return None;
    }
    let code = code(error);
    RECOVERY_HINTS.iter().find(|(c, _)| *c == code).map(|(_, hint)| *hint)
}

/// Shortcuts Windows handles itself, not the window in front, in the parsed
/// key names (win is `cmd`, alt is `option`, ctrl is `control`).
const GLOBAL_COMBOS: &[&[&str]] = &[
    &["cmd"],
    &["cmd", "s"],
    &["cmd", "r"],
    &["cmd", "tab"],
    &["control", "escape"],
    &["option", "tab"],
    &["option", "shift", "tab"],
];

/// True for a `press` of a system-wide shortcut, such as win or alt+tab.
pub fn global_shortcut(cmd: &Command) -> bool {
    if cmd.verb != "press" {
        return false;
    }
    let mut keys: Vec<&str> = strings(cmd, "keys")
        .map(|k| match k.strip_prefix("right") {
            Some(rest) if !rest.is_empty() => rest,
            _ => k,
        })
        .collect();
    keys.sort_unstable();
    keys.dedup();
    GLOBAL_COMBOS.iter().any(|combo| {
        let mut combo = combo.to_vec();
        combo.sort_unstable();
        combo == keys
    })
}

/// `task add "..."`, `task activate ID`, `task done ID`.
pub enum TaskOp {
    Add(String),
    Activate(i64),
    Done(i64),
}

/// What a parsed line asks for.
pub enum Step {
    /// A line for the engine.
    Run(Line),
    /// Zoom into a region of this turn's image, in pixels.
    Inspect([i64; 4]),
    Say(String),
    Note(String),
    Done(String),
    Task(TaskOp),
    /// Something momodive cannot do; the run goes on.
    Unavailable(&'static str),
}

const NO_DRAWING: &str = "momodive cannot draw on the screen, point or copy pictures; use the commands listed \
                          in the prompt";
const NO_OPEN: &str = "momodive works in one window and cannot open apps, folders or links";

pub fn step(cmd: &Command) -> Step {
    let int = |k: &str| cmd.int(k);
    let text = || {
        cmd.args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    // `hold mouse right` is `mouse_right` to the engine.
    let key = || match cmd.args.get("key").and_then(Value::as_str).unwrap_or_default() {
        "mouse" => format!(
            "mouse_{}",
            cmd.args.get("button").and_then(Value::as_str).unwrap_or("left")
        ),
        k => k.to_string(),
    };
    let n = || u32::try_from(int("el")).unwrap_or(0);
    Step::Run(match cmd.verb.as_str() {
        "say" => return Step::Say(text()),
        "note" => return Step::Note(text()),
        "done" => return Step::Done(text()),
        "inspect" => return Step::Inspect([int("x"), int("y"), int("w"), int("h")]),
        "task" => {
            let op = cmd.args.get("op").and_then(Value::as_str).unwrap_or_default();
            return Step::Task(match op {
                "add" => TaskOp::Add(text()),
                "activate" => TaskOp::Activate(int("id")),
                _ => TaskOp::Done(int("id")),
            });
        }
        "open" => return Step::Unavailable(NO_OPEN),
        "move" => Line::Move {
            x: int("x"),
            y: int("y"),
        },
        "click" => Line::Click {
            x: int("x"),
            y: int("y"),
            button: match cmd.args.get("button").and_then(Value::as_str) {
                Some("right") => Button::Right,
                Some("middle") => Button::Middle,
                _ => Button::Left,
            },
            count: u32::try_from(int("count")).unwrap_or(1).clamp(1, 3),
        },
        "double" => Line::Double {
            x: int("x"),
            y: int("y"),
        },
        "drag" => Line::Drag {
            x1: int("x1"),
            y1: int("y1"),
            x2: int("x2"),
            y2: int("y2"),
        },
        "scroll" => Line::Scroll {
            x: int("x"),
            y: int("y"),
            dx: int("dx"),
            dy: int("dy"),
        },
        "type" => Line::Type { text: text() },
        "press" => Line::Press {
            keys: strings(cmd, "keys").map(String::from).collect(),
        },
        "hold" => Line::Hold { key: key() },
        "release" => Line::Release { key: key() },
        "wait" => Line::Wait {
            ms: u64::try_from(int("ms")).unwrap_or(0),
        },
        "el_press" => Line::PressElement { n: n() },
        "el_type" => Line::TypeElement { n: n(), text: text() },
        "el_focus" => Line::FocusElement { n: n() },
        // point, copy and every drawing line.
        _ => return Step::Unavailable(NO_DRAWING),
    })
}

fn strings<'a>(cmd: &'a Command, key: &str) -> impl Iterator<Item = &'a str> {
    cmd.args
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// The observation's elements as the parser reads them; None without any, so
/// element lines are refused with "no element table this turn".
pub fn elements(seen: &Observation) -> Option<Elements> {
    if seen.elements.is_empty() {
        return None;
    }
    let items: BTreeMap<i64, Value> = seen
        .elements
        .iter()
        .map(|e| {
            let mut v = json!({
                "role": e.role, "enabled": e.enabled, "x": e.x, "y": e.y, "w": e.w, "h": e.h,
            });
            for (k, s) in [
                ("title", &e.title),
                ("help", &e.label),
                ("id", &e.id),
                ("value", &e.value),
            ] {
                if let Some(s) = s {
                    v[k] = json!(s);
                }
            }
            (i64::from(e.n), v)
        })
        .collect();
    Some(Elements {
        table: json!(seen.id),
        items,
    })
}

#[cfg(test)]
mod tests {
    use momodive_lines::commands::{Parsed, parse_line};

    use super::*;

    fn parsed(line: &str) -> Command {
        match parse_line(line, Some(800), Some(600), 0, None, true) {
            Some(Parsed::Command(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn codes_are_read_before_the_colon() {
        let e = "element_disabled: the element is disabled";
        assert!(recoverable(e, Mode::Background).is_some());
        assert!(recoverable(e, Mode::Drive).is_none());
        assert!(recoverable("input: blocked", Mode::Background).is_none());
    }

    #[test]
    fn lines_become_engine_lines() {
        assert!(global_shortcut(&parsed("press alt+tab")));
        assert!(global_shortcut(&parsed("press win")));
        assert!(!global_shortcut(&parsed("press ctrl+s")));
        assert!(matches!(step(&parsed("hold mouse right")), Step::Run(Line::Hold { key }) if key == "mouse_right"));
        assert!(matches!(
            step(&parsed("click 5 6 right x2")),
            Step::Run(Line::Click {
                count: 2,
                button: Button::Right,
                ..
            })
        ));
        assert!(matches!(step(&parsed("open \"Notepad\"")), Step::Unavailable(_)));
    }
}
