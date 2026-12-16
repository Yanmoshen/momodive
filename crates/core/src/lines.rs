//! The command lines momodive runs, one action each:
//!
//! ```text
//! press #N            type #N "text"        set #N "text"     focus #N
//! click X Y [left|right|middle] [xN]        double X Y        move X Y
//! drag X1 Y1 X2 Y2    scroll X Y DX DY      type "text"       wait MS
//! press KEY[+KEY]     hold KEY              release KEY       release all
//! ```
//!
//! `#N` is an element of the observation's table; `X Y` are pixels of its
//! image. A line is parsed once: the safety gate and the engine read the same
//! [`Line`], so what was checked is what runs.

use crate::keynames;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Move {
        x: i64,
        y: i64,
    },
    Click {
        x: i64,
        y: i64,
        button: Button,
        count: u32,
    },
    Double {
        x: i64,
        y: i64,
    },
    Drag {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
    },
    Scroll {
        x: i64,
        y: i64,
        dx: i64,
        dy: i64,
    },
    Type {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Hold {
        key: String,
    },
    Release {
        key: String,
    },
    Wait {
        ms: u64,
    },
    PressElement {
        n: u32,
    },
    /// Add text at the end of a field.
    TypeElement {
        n: u32,
        text: String,
    },
    /// Replace the whole text of a field.
    SetElement {
        n: u32,
        text: String,
    },
    FocusElement {
        n: u32,
    },
}

pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_WAIT_MS: u64 = 10_000;

impl Line {
    /// The table element the line names.
    pub fn element(&self) -> Option<u32> {
        match self {
            Line::PressElement { n }
            | Line::TypeElement { n, .. }
            | Line::SetElement { n, .. }
            | Line::FocusElement { n } => Some(*n),
            _ => None,
        }
    }
    /// The frame-pixel point a pointer line acts on (first point for drag).
    pub fn point(&self) -> Option<(i64, i64)> {
        match *self {
            Line::Move { x, y } | Line::Click { x, y, .. } | Line::Double { x, y } | Line::Scroll { x, y, .. } => {
                Some((x, y))
            }
            Line::Drag { x1, y1, .. } => Some((x1, y1)),
            _ => None,
        }
    }
}

/// Arguments, separated by spaces or commas.
pub(crate) fn tokens(rest: &str) -> impl Iterator<Item = &str> {
    rest.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
}

/// A whole or decimal number in the i32 range, rounded half to even like the
/// Python and Swift parsers. No exponents.
pub(crate) fn int(tok: Option<&str>) -> Result<i64, String> {
    let t = tok.ok_or("missing number")?;
    let unsigned = t.strip_prefix('-').unwrap_or(t);
    let (whole, part) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if [whole, part]
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("not a number".into());
    }
    let v = t.parse::<f64>().map_err(|_| "not a number")?;
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&v) {
        return Err("number out of range".into());
    }
    Ok(v.round_ties_even() as i64)
}

/// `#N` and what follows it.
fn element_id(rest: &str) -> Result<(u32, &str), String> {
    let digits = rest.strip_prefix('#').ok_or("missing #N")?;
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let (n, tail) = digits.split_at(end);
    match n.parse::<u32>() {
        Ok(n) if (1..=100_000).contains(&n) && !tail.starts_with(is_word) => Ok((n, tail.trim())),
        _ => Err("bad element id".into()),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_quoted(s: &str) -> bool {
    s.len() >= 2 && s.starts_with(['"', '\'']) && s.chars().next() == s.chars().last()
}

/// The text of a line: quoted (`"` or `'`, with `\\ \" \' \n \t` escapes) or as
/// written. An unknown escape stays as it is, so the client types exactly the
/// text the brain checked.
pub(crate) fn unquote(s: &str) -> Result<String, String> {
    let s = s.trim();
    let Some(quote) = s.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return Ok(s.into());
    };
    let mut escaped = false;
    let closed = s[1..].chars().any(|c| {
        let end = !escaped && c == quote;
        escaped = !escaped && c == '\\';
        end
    });
    if !closed {
        return Err("unterminated string".into());
    }
    if !is_quoted(s) {
        return Ok(s.into());
    }
    let mut out = String::new();
    let mut chars = s[1..s.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(c @ ('"' | '\'' | '\\')) => out.push(c),
            Some(c) => out.extend(['\\', c]),
            None => out.push('\\'),
        }
    }
    Ok(out)
}

fn typed(text: String) -> Result<String, String> {
    match text.chars().count() {
        0 => Err("type needs text".into()),
        n if n > MAX_TYPE_CHARS => Err("text too long".into()),
        _ => Ok(text),
    }
}

/// `ctrl+shift+t`, `alt + f4`, `ctrl++` (ctrl and "+"), in canonical names.
fn combo(rest: &str) -> Result<Vec<String>, String> {
    if rest.is_empty() {
        return Err("missing key".into());
    }
    keynames::parse_combo(rest, true).ok_or_else(|| format!("unknown key in {rest:?}"))
}

fn key(name: &str) -> Result<String, String> {
    keynames::normalize_key(name, true).ok_or_else(|| format!("unknown key {name:?}"))
}

/// Other names models write for a verb.
fn canonical(verb: &str) -> &str {
    match verb {
        "doubleclick" | "double_click" | "dblclick" => "double",
        "rightclick" | "right_click" => "click",
        "mouse_move" | "hover" => "move",
        "key" | "hotkey" | "keypress" => "press",
        "sleep" => "wait",
        "write" => "type",
        v => v,
    }
}

pub fn parse(line: &str) -> Result<Line, String> {
    let line = line.trim();
    let end = line
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    if rest.starts_with(is_word) {
        return Err(format!(
            "unknown verb {}",
            line.split_whitespace().next().unwrap_or_default()
        ));
    }
    let word = word.to_ascii_lowercase();
    let right = matches!(word.as_str(), "rightclick" | "right_click");
    let verb = canonical(&word);
    let rest = rest.trim();
    if matches!(verb, "focus" | "set") || (matches!(verb, "press" | "click" | "type") && rest.starts_with('#')) {
        return element(verb, right, rest);
    }
    let quoted = rest.strip_prefix(':').unwrap_or(rest); // `type: "text"` is accepted too
    let mut toks = tokens(rest);
    Ok(match verb {
        "move" => Line::Move {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "click" => {
            let (x, y) = (int(toks.next())?, int(toks.next())?);
            let mut button = if right { Button::Right } else { Button::Left };
            let mut count = 1;
            for t in toks {
                match t.to_ascii_lowercase().as_str() {
                    "left" => button = Button::Left,
                    "right" => button = Button::Right,
                    "middle" => button = Button::Middle,
                    "x1" => count = 1,
                    "x2" => count = 2,
                    "x3" => count = 3,
                    _ => return Err(format!("unknown click option {t}")),
                }
            }
            Line::Click { x, y, button, count }
        }
        "double" => Line::Double {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "drag" => Line::Drag {
            x1: int(toks.next())?,
            y1: int(toks.next())?,
            x2: int(toks.next())?,
            y2: int(toks.next())?,
        },
        "scroll" => Line::Scroll {
            x: int(toks.next())?,
            y: int(toks.next())?,
            dx: int(toks.next())?,
            dy: int(toks.next())?,
        },
        "type" => Line::Type {
            text: typed(unquote(quoted)?)?,
        },
        "press" => Line::Press { keys: combo(rest)? },
        "hold" | "release" => {
            let mut name = toks.next().ok_or("missing key")?.to_ascii_lowercase();
            if name == "mouse" {
                // hold mouse [left|right|middle] / release mouse [...]: a button, left by default.
                let button = toks
                    .next()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "left".into());
                if !matches!(button.as_str(), "left" | "right" | "middle") {
                    return Err(format!("unknown mouse button {button:?}"));
                }
                name = format!("mouse_{button}");
            } else if !(verb == "release" && name == "all") {
                name = key(&name)?;
            }
            if verb == "hold" {
                Line::Hold { key: name }
            } else {
                Line::Release { key: name }
            }
        }
        "wait" => match int(toks.next())? {
            ms if (0..=MAX_WAIT_MS as i64).contains(&ms) => Line::Wait { ms: ms as u64 },
            _ => return Err("wait out of range".into()),
        },
        "" => return Err("empty line".into()),
        other => return Err(format!("unknown verb {other}")),
    })
}

/// `press #N`, `click #N`, `type #N "text"`, `set #N "text"`, `focus #N`.
fn element(verb: &str, right: bool, rest: &str) -> Result<Line, String> {
    let (n, tail) = element_id(rest)?;
    if verb == "type" {
        if !is_quoted(tail) {
            return Err("type #N needs quoted text".into());
        }
        return Ok(Line::TypeElement {
            n,
            text: typed(unquote(tail)?)?,
        });
    }
    if verb == "set" {
        if !is_quoted(tail) {
            return Err("set #N needs quoted text".into());
        }
        let text = unquote(tail)?;
        // `set #N ""` clears the field.
        if text.chars().count() > MAX_TYPE_CHARS {
            return Err("text too long".into());
        }
        return Ok(Line::SetElement { n, text });
    }
    if right || !tail.is_empty() {
        return Err(format!("{verb} #N takes no options"));
    }
    Ok(if verb == "focus" {
        Line::FocusElement { n }
    } else {
        Line::PressElement { n }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(line: &str) -> Vec<String> {
        match parse(line).unwrap() {
            Line::Press { keys } => keys,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pointer_lines() {
        assert_eq!(parse("move 640 360").unwrap(), Line::Move { x: 640, y: 360 });
        assert_eq!(
            parse("click 640, 360 right x2").unwrap(),
            Line::Click {
                x: 640,
                y: 360,
                button: Button::Right,
                count: 2
            }
        );
        assert_eq!(parse("rightclick 1 2").unwrap(), parse("click 1 2 right").unwrap());
        assert_eq!(parse("drag 1 2 3 4").unwrap().point(), Some((1, 2)));
        assert_eq!(parse("scroll 5 6 0 -3").unwrap().point(), Some((5, 6)));
        for bad in [
            "click",
            "click 1",
            "click 1 two",
            "click 1 2 sideways",
            "move 1e3 2",
            "click 99999999999 1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn element_lines() {
        assert_eq!(parse("press #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(parse("click #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(parse("focus #9").unwrap().element(), Some(9));
        let text = String::from("Jev");
        assert_eq!(
            parse(r#"type #2 "Jev""#).unwrap(),
            Line::TypeElement {
                n: 2,
                text: text.clone()
            }
        );
        assert_eq!(parse(r#"set #2 "Jev""#).unwrap(), Line::SetElement { n: 2, text });
        assert_eq!(
            parse(r#"set #2 """#).unwrap(),
            Line::SetElement {
                n: 2,
                text: String::new()
            }
        );
        for bad in [
            "press #0",
            "press #3 left",
            "rightclick #3",
            "type #2 Jev",
            "type #2 \"\"",
            "set 3 \"a\"",
            "focus 3",
            "press #3x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn typed_text_and_escapes() {
        let text = |line: &str| match parse(line).unwrap() {
            Line::Type { text } => text,
            other => panic!("{other:?}"),
        };
        assert_eq!(text(r#"type "hello \"you\"\n""#), "hello \"you\"\n");
        assert_eq!(text(r#"type "C:\dir""#), r"C:\dir");
        assert_eq!(text("type 你好"), "你好");
        assert!(parse("type \"open").is_err());
        assert!(parse("type").is_err());
        assert!(parse(&format!("type {}", "a".repeat(MAX_TYPE_CHARS + 1))).is_err());
    }

    #[test]
    fn keys_get_canonical_windows_names() {
        assert_eq!(keys("press Ctrl+Shift+T"), ["control", "shift", "t"]);
        assert_eq!(keys("hotkey alt + f4"), ["option", "f4"]);
        assert_eq!(keys("press ctrl++"), ["control", "+"]);
        assert_eq!(keys("press Enter"), ["return"]);
        // Windows: Delete deletes forward; Backspace is its own key.
        assert_eq!(keys("press shift+delete"), ["shift", "forwarddelete"]);
        assert_eq!(keys("press backspace"), ["delete"]);
        assert_eq!(parse("hold Ctrl").unwrap(), Line::Hold { key: "control".into() });
        assert_eq!(
            parse("hold mouse").unwrap(),
            Line::Hold {
                key: "mouse_left".into()
            }
        );
        assert_eq!(parse("release all").unwrap(), Line::Release { key: "all".into() });
        for bad in ["press", "press ctrl+nope", "hold all", "hold mouse up", "press +"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn waits_and_unknown_verbs() {
        assert_eq!(parse("wait 250").unwrap(), Line::Wait { ms: 250 });
        for bad in [
            "wait 10001",
            "wait -1",
            "",
            "open \"Notepad\"",
            "say \"hi\"",
            "clicks 1 2",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
