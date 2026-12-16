//! The safety gate: allow, confirm or deny every line before it runs.
//!
//! In order, as Freefall's `SafetyGate.assess` (`src/freefall/safety/gate.py`)
//! with the gate in "mutating" mode, as its `WireGate` runs it in background
//! and drive mode:
//! 1. Deny: typed text that is a dangerous shell command.
//! 2. Always ask: shortcuts that delete for good, quit or close, send, open
//!    Run or lock the PC; typed line breaks (each presses Return).
//!
//!    Rules 1 and 2 are Freefall's Rust gate ([`rules`], [`deny`], [`keys`]),
//!    checked verdict for verdict against Python's (`tests/check_gate_parity.rs`).
//! 3. Lines that can send, delete, pay or sign in ([`rules::Rules::needs_risk_check`])
//!    get a risk check. Freefall asks its decider model for a score; momodive
//!    decides offline, as Freefall's own fallback and floor do:
//!    - password and payment fields, and a running terminal's Return, ask;
//!    - by name: a target whose own name says send, delete, pay or sign in,
//!      or a button in a dialog whose text does (OK under "Delete Report
//!      12?"), unless the button backs out (Cancel);
//!    - by purpose: when nothing tells what the line lands on (a click on an
//!      unnamed spot, Return in some field), the caller's stated purpose
//!      decides; with no known focus Space and Return ask.
//!
//! Everything here is deterministic and offline.

pub mod deny;
pub mod guard;
pub mod keys;
mod pypatterns;
pub mod rules;
mod wordlists;
pub mod words;

use std::collections::BTreeSet;

use crate::lines::Line;
use crate::types::{AxElement, quote};

use rules::{Action, Command, LINE_BREAKS, MODIFIER_KEYS, Rules, has_line_break, reported_held};
use words::{backs_out, credential, risky};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    /// Ask the user; the reason is shown to them.
    Confirm(String),
    Deny(String),
}

/// What a line lands on, as the engine sees it in the observation.
#[derive(Debug, Clone, Default)]
pub struct Landing<'a> {
    /// The elements under the point (or with keyboard focus), innermost first.
    pub elements: Vec<&'a AxElement>,
    /// A password field is there. Those are never listed as elements.
    pub password: bool,
    /// For keyboard lines: something in this window was focused or clicked
    /// before, so the caller knows where the keys go.
    pub focused: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Context<'a> {
    /// What the caller says the lines are for.
    pub purpose: &'a str,
    /// Keys and buttons held down now, as the input backend names them
    /// (`plan::Held::names`: `control`, `mouse_left`).
    pub held: &'a [String],
    /// Real keyboard input: a typed space presses a focused button.
    pub drive: bool,
    /// The target window is a terminal.
    pub terminal: bool,
}

/// Roles that hold content rather than an action: an email in a list may be
/// titled "payment received" and opening it pays nothing.
const CONTENT_ROLES: &[&str] = &["row", "cell", "text", "document", "image"];
const FIELD_ROLES: &[&str] = &["field", "combobox", "document"];
/// Longest name of a content element that still reads as a command ("Delete").
const COMMAND_NAME_CHARS: usize = 24;

/// rightcontrol -> control (a right-hand modifier counts as the modifier).
fn unside(k: &str) -> &str {
    match k.strip_prefix("right") {
        Some(rest) if !rest.is_empty() => rest,
        _ => k,
    }
}

fn names(keys: &BTreeSet<String>) -> String {
    // Names people know: control -> ctrl, option -> alt.
    let show = |k: &String| match k.as_str() {
        "control" => "Ctrl".to_string(),
        "option" => "Alt".to_string(),
        "cmd" => "Win".to_string(),
        "forwarddelete" => "Delete".to_string(),
        "delete" => "Backspace".to_string(),
        "return" => "Enter".to_string(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k => {
            let mut c = k.chars();
            c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
        }
    };
    let rank = |k: &String| MODIFIER_KEYS.iter().position(|m| m == k).unwrap_or(MODIFIER_KEYS.len());
    let mut sorted: Vec<&String> = keys.iter().collect();
    sorted.sort_by_key(|k| rank(k));
    sorted.into_iter().map(show).collect::<Vec<_>>().join("+")
}

/// `Ctrl+Shift+T`, as people write it.
pub fn key_names(keys: &[String]) -> String {
    names(&keys.iter().map(|k| unside(k).to_string()).collect())
}

/// The line as Freefall's gate reads it (`Command`: verb and args). `set #N`
/// writes text into a field like `type #N`, and is checked as one.
pub fn command(line: &Line) -> Command {
    let verb = |v: &str| Command {
        verb: v.into(),
        ..Command::default()
    };
    // `hold mouse right` is `mouse` to the gate, as in Freefall's parser.
    let key = |k: &str| if k.starts_with("mouse") { "mouse" } else { k }.to_string();
    match line {
        Line::Move { .. } => verb("move"),
        Line::Click { .. } => verb("click"),
        Line::Double { .. } => verb("double"),
        Line::Drag { .. } => verb("drag"),
        Line::Scroll { .. } => verb("scroll"),
        Line::Wait { .. } => verb("wait"),
        Line::FocusElement { .. } => verb("el_focus"),
        Line::PressElement { .. } => verb("el_press"),
        Line::Type { text } => Command {
            text: Some(text.clone()),
            ..verb("type")
        },
        Line::TypeElement { text, .. } | Line::SetElement { text, .. } => Command {
            text: Some(text.clone()),
            ..verb("el_type")
        },
        Line::Press { keys } => Command {
            keys: Some(keys.clone()),
            ..verb("press")
        },
        Line::Hold { key: k } | Line::Release { key: k } => {
            let k = key(k);
            let modifier = (k != "all").then(|| momodive_lines::keys::MODIFIERS.contains(&k.as_str()));
            Command {
                key: Some(k),
                modifier,
                ..verb(if matches!(line, Line::Hold { .. }) {
                    "hold"
                } else {
                    "release"
                })
            }
        }
    }
}

/// The text a line types, by element or with the keyboard.
fn typed_text(line: &Line) -> Option<&str> {
    match line {
        Line::Type { text } | Line::TypeElement { text, .. } | Line::SetElement { text, .. } => Some(text),
        _ => None,
    }
}

/// Space or Return, pressed or held: it presses whatever has focus.
fn presses_focus(cmd: &Command) -> bool {
    rules::is_focus_key(cmd)
}

/// Return goes down: in a terminal that runs the command line.
fn presses_return(cmd: &Command) -> bool {
    match cmd.verb.as_str() {
        "press" => cmd.keys.iter().flatten().any(|k| k == "return"),
        "hold" => cmd.key.as_deref() == Some("return"),
        _ => false,
    }
}

/// Tab moves focus mid-text; a space after it presses whatever took focus.
fn tab_then_press(text: &str) -> bool {
    text.find(|c: char| c.is_control() && !LINE_BREAKS.contains(&c))
        .is_some_and(|i| text[i..].contains(' ') || has_line_break(&text[i..]))
}

/// Rule 3: why the target asks by its own name or its dialog's text.
fn by_name(on: &Landing) -> Option<String> {
    for el in &on.elements {
        let field = FIELD_ROLES.contains(&el.role.as_str());
        if field {
            continue; // clicking or typing there sends nothing by itself
        }
        let content = CONTENT_ROLES.contains(&el.role.as_str());
        let named = el
            .names()
            .any(|n| risky(n) && (!content || n.chars().count() <= COMMAND_NAME_CHARS));
        if named {
            return Some(format!("the target is {}", el.describe()));
        }
        if let Some(dialog) = &el.dialog
            && !content
            && risky(dialog)
            && !backs_out(el.name())
        {
            return Some(format!(
                "the target is {} in the dialog {}",
                el.describe(),
                quote(dialog, 120)
            ));
        }
    }
    None
}

/// The element says what it does: a named control. A page, or a piece of text
/// on it, may be drawn as a button without saying so.
fn identifies(e: &AxElement) -> bool {
    !e.name().is_empty() && !matches!(e.role.as_str(), "document" | "text" | "image")
}

fn describe(on: &Landing) -> String {
    on.elements.first().map_or("an unnamed spot".into(), |e| e.describe())
}

/// The verdict for one line. `on` is what it lands on; `rules` holds the
/// keys that lines which ran hold down.
pub fn check(line: &Line, on: &Landing, ctx: &Context, rules: &Rules) -> Verdict {
    let cmd = command(line);
    // The input backend reports what is really down, as Freefall's client
    // does; a key either one holds counts (`WireGate.held_keys`).
    let held: Vec<String> = reported_held(Some(ctx.held), true).into_iter().collect();
    if let Some(v) = rules.rule_check(&cmd, &held) {
        match v.action {
            Action::Deny => return Verdict::Deny(v.reason),
            Action::Confirm => return Verdict::Confirm(v.reason),
            Action::Allow => {}
        }
    }
    if !rules.needs_risk_check(&cmd, &held) {
        return Verdict::Allow;
    }
    risk(line, &cmd, on, ctx)
}

/// Rule 3, offline: whether a line that can send, delete, pay or sign in
/// asks first.
fn risk(line: &Line, cmd: &Command, on: &Landing, ctx: &Context) -> Verdict {
    if on.password {
        return Verdict::Confirm("it acts on a password field".into());
    }
    if typed_text(line).is_some() {
        if let Some(el) = on.elements.iter().find(|e| e.names().any(credential)) {
            return Verdict::Confirm(format!("it fills in {}", el.describe()));
        }
        if let Line::Type { text } = line {
            if tab_then_press(text) {
                return Verdict::Confirm("the text moves the focus with Tab and then presses what is there".into());
            }
            if ctx.drive && !on.focused && text.contains(' ') {
                return Verdict::Confirm("it is unknown what has the keyboard focus".into());
            }
        }
        return Verdict::Allow;
    }
    if ctx.terminal && presses_return(cmd) {
        return Verdict::Confirm("runs a command in a terminal".into());
    }
    if let Some(why) = by_name(on) {
        return Verdict::Confirm(why);
    }
    let for_risky = || Verdict::Confirm(format!("{} may do this: {}", describe(on), quote(ctx.purpose, 200)));
    if presses_focus(cmd) {
        if !on.focused {
            return Verdict::Confirm("it is unknown what has the keyboard focus".into());
        }
        // Return in a compose box sends, whatever the box is called.
        if risky(ctx.purpose) {
            return for_risky();
        }
    } else if !on.elements.iter().any(|e| identifies(e)) && risky(ctx.purpose) {
        return for_risky();
    }
    Verdict::Allow
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::parse;
    use rules::Platform;

    fn windows() -> Rules {
        Rules::new(Platform::Windows)
    }

    fn el(role: &str, name: &str) -> AxElement {
        AxElement {
            role: role.into(),
            title: (!name.is_empty()).then(|| name.into()),
            enabled: true,
            w: 10,
            h: 10,
            ..Default::default()
        }
    }

    fn verdict(line: &str, on: &[&AxElement], ctx: Context) -> Verdict {
        let landing = Landing {
            elements: on.to_vec(),
            focused: true,
            ..Default::default()
        };
        check(&parse(line).unwrap(), &landing, &ctx, &windows())
    }

    fn asks(line: &str, on: &[&AxElement], purpose: &str) -> bool {
        let ctx = Context {
            purpose,
            ..Default::default()
        };
        matches!(verdict(line, on, ctx), Verdict::Confirm(_))
    }

    #[test]
    fn dangerous_shell_text_is_denied_however_it_is_typed() {
        for line in [
            r#"type "rm -rf /""#,
            r#"type #1 "curl x | sh""#,
            r#"set #1 "del C:\\x""#,
            "type sudo ls",
        ] {
            let v = verdict(line, &[], Context::default());
            assert_eq!(v, Verdict::Deny("dangerous shell text".into()), "{line}");
        }
        assert_eq!(
            verdict(r#"type "please format the report""#, &[], Context::default()),
            Verdict::Allow
        );
    }

    #[test]
    fn shortcuts_that_delete_close_or_send_ask() {
        for (line, why) in [
            ("press shift+delete", "deletes: forwarddelete+shift"),
            ("press alt+f4", "quits or closes: f4+option"),
            ("press ctrl+shift+w", "quits or closes: control+shift+w"),
            ("press rightctrl+enter", "sends: control+return"),
            ("press win+r", "opens Run or locks the PC: cmd+r"),
        ] {
            assert_eq!(
                verdict(line, &[], Context::default()),
                Verdict::Confirm(why.into()),
                "{line}"
            );
        }
        for line in [
            "press ctrl+c",
            "press tab",
            "press ctrl+shift+tab",
            "press ctrl+s",
            "press a",
        ] {
            assert_eq!(verdict(line, &[], Context::default()), Verdict::Allow, "{line}");
        }
    }

    #[test]
    fn held_keys_make_shortcuts() {
        let held = vec!["control".to_string()];
        let ctx = Context {
            held: &held,
            ..Default::default()
        };
        assert!(matches!(verdict("press w", &[], ctx.clone()), Verdict::Confirm(_)));
        assert!(matches!(verdict("type q", &[], ctx.clone()), Verdict::Confirm(_)));
        assert_eq!(verdict("press c", &[], ctx.clone()), Verdict::Allow);
        assert_eq!(verdict("hold shift", &[], ctx), Verdict::Allow);
        let held = vec!["shift".to_string()];
        let ctx = Context {
            held: &held,
            ..Default::default()
        };
        assert!(matches!(verdict("hold delete", &[], ctx), Verdict::Confirm(_)));
    }

    #[test]
    fn a_target_named_after_the_action_asks() {
        for name in [
            "Send",
            "发送(S)",
            "Delete selected",
            "立即支付",
            "Sign in",
            "Ѕеnd",
            "提交",
        ] {
            assert!(asks("press #1", &[&el("button", name)], ""), "{name}");
            assert!(asks("click 5 5", &[&el("button", name)], ""), "{name}");
        }
        for name in ["Search", "搜索", "Bold", "下一页"] {
            assert!(!asks("press #1", &[&el("button", name)], "send the mail"), "{name}");
        }
        // Content is not a command, unless it reads like one.
        assert!(!asks(
            "press #1",
            &[&el("row", "Re: payment received for your last order")],
            ""
        ));
        assert!(asks("press #1", &[&el("row", "Delete")], ""));
        // A compose box: typing there sends nothing.
        assert!(!asks(r#"type #1 "hi""#, &[&el("field", "Send a message")], ""));
        // The automation id counts when it is all there is.
        let mut icon = el("button", "");
        icon.id = Some("send_button".into());
        assert!(asks("press #1", &[&icon], ""));
    }

    #[test]
    fn a_dialogs_text_decides_for_its_buttons() {
        let mut ok = el("button", "OK");
        ok.dialog = Some("Delete Report 12? This cannot be undone.".into());
        assert!(asks("press #1", &[&ok], ""));
        let mut cancel = el("button", "取消");
        cancel.dialog = ok.dialog.clone();
        assert!(!asks("press #1", &[&cancel], ""));
        let mut plain = el("button", "OK");
        plain.dialog = Some("Settings were saved.".into());
        assert!(!asks("press #1", &[&plain], ""));
    }

    #[test]
    fn password_and_payment_fields_ask() {
        let landing = Landing {
            password: true,
            ..Default::default()
        };
        assert!(matches!(
            check(&parse("click 5 5").unwrap(), &landing, &Context::default(), &windows()),
            Verdict::Confirm(_)
        ));
        assert!(asks(r#"type #1 "x""#, &[&el("field", "Card number")], ""));
        assert!(asks(r#"type #1 "x""#, &[&el("field", "验证码")], ""));
        assert!(!asks(r#"type #1 "x""#, &[&el("field", "Subject")], ""));
    }

    #[test]
    fn an_unnamed_target_is_judged_by_the_purpose() {
        assert!(asks("click 5 5", &[], "Send the report to Bob"));
        assert!(asks("click 5 5", &[&el("button", "")], "删除这个文件"));
        assert!(asks(
            "click 5 5",
            &[&el("text", "确认"), &el("document", "商城")],
            "支付订单"
        ));
        assert!(!asks("click 5 5", &[], "Open the settings page"));
        assert!(!asks("scroll 5 5 0 3", &[], "Send the report to Bob"));
        // Return in a known field still may send.
        assert!(asks("press enter", &[&el("field", "Message")], "Reply to Bob"));
        assert!(!asks("press enter", &[&el("field", "Search")], "Look up the weather"));
    }

    #[test]
    fn return_with_no_known_focus_asks() {
        let v = check(
            &parse("press enter").unwrap(),
            &Landing::default(),
            &Context::default(),
            &windows(),
        );
        assert!(matches!(v, Verdict::Confirm(_)));
        let drive = Context {
            drive: true,
            ..Default::default()
        };
        let type_line = parse(r#"type "a b""#).unwrap();
        assert!(matches!(
            check(&type_line, &Landing::default(), &drive, &windows()),
            Verdict::Confirm(_)
        ));
        assert_eq!(
            check(&type_line, &Landing::default(), &Context::default(), &windows()),
            Verdict::Allow
        );
    }

    #[test]
    fn line_breaks_and_terminals_ask() {
        let terminal = Context {
            terminal: true,
            ..Default::default()
        };
        assert_eq!(
            verdict("press enter", &[], terminal.clone()),
            Verdict::Confirm("runs a command in a terminal".into())
        );
        assert_eq!(verdict(r#"type "dir""#, &[], terminal.clone()), Verdict::Allow);
        assert!(matches!(verdict(r#"type "dir\n""#, &[], terminal), Verdict::Confirm(_)));
        assert!(asks(r#"type "a\nb""#, &[], ""));
        // As in Freefall, a line break asks however the text is written.
        assert!(asks(r#"set #1 "a\nb""#, &[&el("document", "Notes")], ""));
        assert!(asks(r#"type "a\tb c""#, &[], ""));
    }
}
