//! The safety gate: allow, confirm or deny every line before it runs.
//!
//! In order:
//! 1. Deny: typed text that is a dangerous shell command ([`deny`]).
//! 2. Always ask: shortcuts that delete for good, close or send; typed line
//!    breaks (each presses Return); running a command in a terminal; password
//!    and payment fields.
//! 3. Ask by name: a target whose own name says send, delete, pay or sign in,
//!    or a button in a dialog whose text does (OK under "Delete Report 12?"),
//!    unless the button backs out (Cancel).
//! 4. Ask by purpose: when nothing tells what the line lands on (a click on
//!    an unnamed spot, Return in some field), the caller's stated purpose
//!    decides.
//!
//! Everything here is deterministic and offline. It follows the rules and
//! word lists of Freefall's gate (`src/freefall/safety/gate.py`) on Windows,
//! with one parsed [`Line`] for both checking and running.

pub mod deny;
pub mod guard;
mod pypatterns;
mod wordlists;
pub mod words;

use std::collections::BTreeSet;

use crate::lines::Line;
use crate::types::{AxElement, quote};

use deny::{deny_text, normalize_for_deny, windows_deny_text};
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
    /// Keys and buttons held down now (`plan::Held::names`).
    pub held: &'a [String],
    /// Real keyboard input: a typed space presses a focused button.
    pub drive: bool,
    /// The target window is a terminal.
    pub terminal: bool,
}

// Shift+Delete deletes files without the Recycle Bin.
const DELETE_COMBOS: &[&[&str]] = &[&["shift", "forwarddelete"]];
// Alt+F4 closes the window or app, Ctrl+F4 and Ctrl+W a tab or document,
// Ctrl+Q quits: unsaved work may be lost. A chord that contains one asks too.
const CLOSE_COMBOS: &[&[&str]] = &[
    &["option", "f4"],
    &["control", "f4"],
    &["control", "w"],
    &["control", "q"],
];
// Ctrl+Enter (Outlook, Gmail, Teams) and Alt+S (Outlook, QQ) send.
const SEND_COMBOS: &[&[&str]] = &[&["control", "return"], &["option", "s"]];
// Navigation, clipboard and view shortcuts that cannot send, delete or buy.
const SAFE_COMBOS: &[&[&str]] = &[
    &["control", "l"],
    &["control", "t"],
    &["control", "f"],
    &["control", "c"],
    &["control", "a"],
    &["control", "z"],
    &["control", "r"],
    &["control", "tab"],
    &["control", "="],
    &["control", "+"],
    &["control", "-"],
    &["shift", "tab"],
    &["option", "tab"],
    &["control", "shift", "tab"],
    &["control", "shift", "t"],
];
const SAFE_KEYS: &[&str] = &[
    "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end",
];
/// Space and Return press whatever has keyboard focus.
const FOCUS_KEYS: &[&str] = &["return", "space"];
const MODIFIER_KEYS: &[&str] = &["cmd", "control", "option", "shift", "fn"];
const CHORD_MODIFIERS: &[&str] = &["cmd", "control", "option"];
/// Characters that type as Return.
const LINE_BREAKS: &[char] = &[
    '\n', '\r', '\x03', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
];
/// Roles that hold content rather than an action: an email in a list may be
/// titled "payment received" and opening it pays nothing.
const CONTENT_ROLES: &[&str] = &["row", "cell", "text", "document", "image"];
const FIELD_ROLES: &[&str] = &["field", "combobox", "document"];
/// Longest name of a content element that still reads as a command ("Delete").
const COMMAND_NAME_CHARS: usize = 24;

fn has_line_break(text: &str) -> bool {
    text.chars().any(|c| LINE_BREAKS.contains(&c))
}

/// rightcontrol -> control (a right-hand modifier counts as the modifier).
fn unside(k: &str) -> &str {
    match k.strip_prefix("right") {
        Some(rest) if !rest.is_empty() => rest,
        _ => k,
    }
}

/// The key a typed character goes down as, for chords under held keys.
fn typed_key(c: char) -> String {
    match c {
        c if LINE_BREAKS.contains(&c) => "return".into(),
        ' ' => "space".into(),
        '\t' => "tab".into(),
        c => c.to_lowercase().collect(),
    }
}

fn held_keys(held: &[String]) -> BTreeSet<String> {
    held.iter()
        .filter(|k| !k.starts_with("mouse"))
        .map(|k| unside(k).to_string())
        .collect()
}

fn mouse_held(held: &[String]) -> bool {
    held.iter().any(|k| k.starts_with("mouse"))
}

fn contains_any(combos: &[&[&str]], keys: &BTreeSet<String>) -> bool {
    combos.iter().any(|c| c.iter().all(|k| keys.contains(*k)))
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

fn combo(keys: &BTreeSet<String>) -> Option<Verdict> {
    let what = if contains_any(DELETE_COMBOS, keys) {
        "deletes for good"
    } else if contains_any(CLOSE_COMBOS, keys) {
        "closes a window or quits the app"
    } else if contains_any(SEND_COMBOS, keys) {
        "sends"
    } else {
        return None;
    };
    Some(Verdict::Confirm(format!("{} {what}", names(keys))))
}

/// The keys the line puts down together with the keys already held.
fn keys_down(line: &Line, held: &[String]) -> BTreeSet<String> {
    let mut keys: BTreeSet<String> = match line {
        Line::Press { keys } => keys.iter().map(|k| unside(k).to_string()).collect(),
        Line::Hold { key } if !key.starts_with("mouse") => [unside(key).to_string()].into(),
        _ => return BTreeSet::new(),
    };
    keys.extend(held_keys(held));
    keys
}

/// The text a line types, by element or with the keyboard.
fn typed_text(line: &Line) -> Option<&str> {
    match line {
        Line::Type { text } | Line::TypeElement { text, .. } | Line::SetElement { text, .. } => Some(text),
        _ => None,
    }
}

/// Rules 1 and 2, from the line alone.
fn rules(line: &Line, ctx: &Context) -> Option<Verdict> {
    if let Some(text) = typed_text(line) {
        // The Windows check reads the raw text: normalizing drops
        // backslashes, which are path separators there.
        if deny_text(&normalize_for_deny(text)) || windows_deny_text(text) {
            return Some(Verdict::Deny("dangerous shell text".into()));
        }
    }
    if let Line::Type { text } = line {
        // An element line sets the field's value: no key is pressed there.
        if has_line_break(text) {
            let what = if ctx.terminal {
                "runs a command in a terminal"
            } else {
                "types a line break, which presses Enter"
            };
            return Some(Verdict::Confirm(what.into()));
        }
        let held = held_keys(ctx.held);
        if held.iter().any(|k| CHORD_MODIFIERS.contains(&k.as_str())) {
            // Under a held Ctrl or Alt each typed character is a shortcut.
            for c in text.chars() {
                let mut keys = held.clone();
                keys.insert(typed_key(c));
                if let Some(v) = combo(&keys) {
                    return Some(v);
                }
            }
        }
    }
    let keys = keys_down(line, ctx.held);
    // A shortcut fires once a key that is not a modifier is down with it.
    if keys.iter().any(|k| !MODIFIER_KEYS.contains(&k.as_str())) {
        if let Some(v) = combo(&keys) {
            return Some(v);
        }
        if ctx.terminal && keys.contains("return") {
            return Some(Verdict::Confirm("runs a command in a terminal".into()));
        }
    }
    None
}

/// Space or Return, pressed or held: it presses whatever has focus.
fn presses_focus(line: &Line) -> bool {
    match line {
        Line::Press { keys } => keys.iter().any(|k| FOCUS_KEYS.contains(&k.as_str())),
        Line::Hold { key } => FOCUS_KEYS.contains(&key.as_str()),
        _ => false,
    }
}

/// Tab moves focus mid-text; a space after it presses whatever took focus.
fn tab_then_press(text: &str) -> bool {
    text.find(|c: char| c.is_control() && !LINE_BREAKS.contains(&c))
        .is_some_and(|i| text[i..].contains(' ') || has_line_break(&text[i..]))
}

/// Whether the line can send, delete or pay at all.
fn acts(line: &Line, ctx: &Context) -> bool {
    match line {
        Line::Move { .. } | Line::Scroll { .. } | Line::Wait { .. } | Line::FocusElement { .. } => false,
        Line::Click { .. } | Line::Double { .. } | Line::Drag { .. } => true,
        Line::PressElement { .. } | Line::TypeElement { .. } | Line::SetElement { .. } | Line::Type { .. } => true,
        Line::Press { keys } => {
            let set: BTreeSet<&str> = keys.iter().map(|k| unside(k)).collect();
            let safe_keys = set.iter().all(|k| SAFE_KEYS.contains(k));
            let safe_combo = SAFE_COMBOS
                .iter()
                .any(|c| c.iter().copied().collect::<BTreeSet<_>>() == set);
            !(safe_keys || safe_combo)
        }
        // Button presses, the same as a click; a button fires where it is let go.
        Line::Hold { key } if key.starts_with("mouse") => true,
        Line::Release { key } => key.starts_with("mouse") || (key == "all" && mouse_held(ctx.held)),
        Line::Hold { key } => !MODIFIER_KEYS.contains(&unside(key)) && !SAFE_KEYS.contains(&key.as_str()),
    }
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

/// The verdict for one line. `on` is what it lands on.
pub fn check(line: &Line, on: &Landing, ctx: &Context) -> Verdict {
    if let Some(v) = rules(line, ctx) {
        return v;
    }
    if !acts(line, ctx) {
        return Verdict::Allow;
    }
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
    if let Some(why) = by_name(on) {
        return Verdict::Confirm(why);
    }
    let for_risky = || Verdict::Confirm(format!("{} may do this: {}", describe(on), quote(ctx.purpose, 200)));
    if presses_focus(line) {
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
        check(&parse(line).unwrap(), &landing, &ctx)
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
            ("press shift+delete", "Shift+Delete deletes for good"),
            ("press alt+f4", "Alt+F4 closes a window or quits the app"),
            ("press ctrl+shift+w", "Ctrl+Shift+W closes a window or quits the app"),
            ("press rightctrl+enter", "Ctrl+Enter sends"),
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
            check(&parse("click 5 5").unwrap(), &landing, &Context::default()),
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
        let v = check(&parse("press enter").unwrap(), &Landing::default(), &Context::default());
        assert!(matches!(v, Verdict::Confirm(_)));
        let drive = Context {
            drive: true,
            ..Default::default()
        };
        let type_line = parse(r#"type "a b""#).unwrap();
        assert!(matches!(
            check(&type_line, &Landing::default(), &drive),
            Verdict::Confirm(_)
        ));
        assert_eq!(
            check(&type_line, &Landing::default(), &Context::default()),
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
        // Set as a value: no key is pressed.
        assert!(!asks(r#"set #1 "a\nb""#, &[&el("document", "Notes")], ""));
        assert!(asks(r#"type "a\tb c""#, &[], ""));
    }
}
