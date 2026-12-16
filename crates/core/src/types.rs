//! Types shared by the engine, the backends and the front ends.

use serde::{Deserialize, Serialize};

/// How commands reach an app.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Plan every event, post nothing.
    DryRun,
    /// Act on the target window only, without the user's pointer or keyboard.
    #[default]
    Background,
    /// Real mouse and keyboard input. Needs the user's permission.
    Drive,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::DryRun => "dry-run",
            Mode::Background => "background",
            Mode::Drive => "drive",
        }
    }
}

/// One element of a window's numbered table, rect in pixels of the frame.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct AxElement {
    pub n: u32,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub enabled: bool,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
    /// Title and text of the dialog the element sits in, for the safety gate.
    #[serde(skip)]
    pub dialog: Option<String>,
    /// Which window of the view it is in, 0 the topmost.
    #[serde(skip)]
    pub layer: usize,
    /// The backend's own number for it, good until the next tree is read.
    #[serde(skip)]
    pub handle: usize,
}

impl AxElement {
    /// Every name the element goes by (title, tooltip, automation id).
    pub fn names(&self) -> impl Iterator<Item = &str> {
        [&self.title, &self.label, &self.id]
            .into_iter()
            .filter_map(|s| s.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }

    /// The visible name: title, then tooltip, then automation id.
    pub fn name(&self) -> &str {
        self.names().next().unwrap_or("")
    }

    /// `button "Send"`. App text: untrusted, capped at 80 characters.
    pub fn describe(&self) -> String {
        match self.name() {
            "" => self.role.clone(),
            name => format!("{} {}", self.role, quote(name, 80)),
        }
    }

    pub fn contains(&self, x: i64, y: i64) -> bool {
        contains([self.x, self.y, self.w, self.h], x, y)
    }
}

pub fn contains([rx, ry, w, h]: [i64; 4], x: i64, y: i64) -> bool {
    x >= rx && y >= ry && x < rx + w && y < ry + h
}

/// App text on one line, in double quotes, at most `max` characters.
pub fn quote(text: &str, max: usize) -> String {
    let mut out = String::from("\"");
    for (i, c) in text.chars().enumerate() {
        if i == max {
            out.push('…');
            break;
        }
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_quotes() {
        let e = AxElement {
            role: "button".into(),
            title: Some("  ".into()),
            label: Some("Move to \"Trash\"\nnow".into()),
            id: Some("del".into()),
            ..Default::default()
        };
        assert_eq!(e.names().collect::<Vec<_>>(), ["Move to \"Trash\"\nnow", "del"]);
        assert_eq!(e.describe(), r#"button "Move to \"Trash\" now""#);
        assert_eq!(quote("abcdef", 3), "\"abc…\"");
    }
}
