//! Command lines out of a model's reply, each as soon as it is complete.
//! Follows `LineParser` and `parse_line` in Freefall's `commands.py`.

use crate::lines::{self, Line};
use crate::model::Space;

const GRID: i64 = 1000;

/// One line of the planner.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// A line for the engine, in pixels.
    Run(Line),
    /// Look at a part of the window closely, `[x, y, w, h]` in pixels.
    Inspect([i64; 4]),
    Say(String),
    Note(String),
    Done(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// The line as the model wrote it, and what it means.
    Step(String, Step),
    Rejected(String, String),
}

pub struct LineParser {
    size: [u32; 2],
    space: Space,
    buffer: String,
    /// Lines that are no commands.
    pub prose: Vec<String>,
}

impl LineParser {
    /// `size` is the image's, in pixels.
    pub fn new(size: [u32; 2], space: Space) -> LineParser {
        LineParser {
            size,
            space,
            buffer: String::new(),
            prose: Vec::new(),
        }
    }

    pub fn feed(&mut self, text: &str) -> Vec<Parsed> {
        self.buffer.push_str(text);
        let mut out = Vec::new();
        while let Some(end) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=end).collect();
            out.extend(self.line(&line));
        }
        out
    }

    /// The last line, when the reply ends without a line break.
    pub fn flush(&mut self) -> Option<Parsed> {
        let line = std::mem::take(&mut self.buffer);
        self.line(&line)
    }

    fn line(&mut self, line: &str) -> Option<Parsed> {
        let raw = clean(line);
        if raw.is_empty() || raw.starts_with('#') || raw.starts_with("//") {
            return None;
        }
        match self.step(&raw) {
            Ok(Some(step)) => Some(Parsed::Step(raw, step)),
            Ok(None) => {
                self.prose.push(raw);
                None
            }
            Err(why) => Some(Parsed::Rejected(raw, why)),
        }
    }

    /// `None` for prose.
    fn step(&self, raw: &str) -> Result<Option<Step>, String> {
        let end = raw
            .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
            .unwrap_or(raw.len());
        let (verb, rest) = raw.split_at(end);
        // "Type the query into the box" is prose, not a command.
        let sentence = verb.starts_with(|c: char| c.is_ascii_uppercase());
        let text = || {
            let rest = rest.trim();
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            lines::unquote(rest).map(Some)
        };
        let step = match verb.to_ascii_lowercase().as_str() {
            "say" | "speak" | "answer" => text()?.map(Step::Say),
            "note" | "remember" => text()?.map(Step::Note),
            "done" | "finish" | "finished" | "complete" => text()?.map(Step::Done),
            "inspect" | "zoom" => self.inspect(rest)?.map(Step::Inspect),
            _ => match lines::parse(raw) {
                Ok(line) => Some(Step::Run(self.to_pixels(line)?)),
                Err(e) if sentence || e.starts_with("unknown verb") || e == "empty line" => None,
                Err(e) => return Err(e),
            },
        };
        let quoted = rest.trim_start_matches([':', ' ']).starts_with(['"', '\'', '#']);
        let words = matches!(
            step,
            Some(Step::Say(_) | Step::Note(_) | Step::Done(_) | Step::Run(Line::Type { .. }))
        );
        Ok(step.filter(|_| !(sentence && words && !quoted && !rest.trim().is_empty())))
    }

    fn inspect(&self, rest: &str) -> Result<Option<[i64; 4]>, String> {
        let mut toks = lines::tokens(rest);
        let mut next = || lines::int(toks.next()).map_err(|_| "inspect needs X Y W H".to_string());
        let [x, y, w, h] = [next()?, next()?, next()?, next()?];
        if w <= 0 || h <= 0 {
            return Err("inspect needs positive W H".into());
        }
        let (x, y) = self.place(x, y)?;
        let [fw, fh] = self.size.map(i64::from);
        Ok(Some(match self.space {
            Space::Pixels => [x, y, w, h],
            Space::Norm1000 => [x, y, (w.min(GRID) * fw / GRID).max(1), (h.min(GRID) * fh / GRID).max(1)],
        }))
    }

    /// A point as the model writes it, checked and in pixels.
    fn place(&self, x: i64, y: i64) -> Result<(i64, i64), String> {
        let [w, h] = self.size.map(i64::from);
        match self.space {
            Space::Pixels if (0..w).contains(&x) && (0..h).contains(&y) => Ok((x, y)),
            Space::Norm1000 if (0..=GRID).contains(&x) && (0..=GRID).contains(&y) => {
                Ok((x.min(GRID - 1) * w / GRID, y.min(GRID - 1) * h / GRID))
            }
            _ => Err(format!("{x} {y} is outside the screenshot")),
        }
    }

    fn to_pixels(&self, mut line: Line) -> Result<Line, String> {
        match &mut line {
            Line::Move { x, y } | Line::Click { x, y, .. } | Line::Double { x, y } | Line::Scroll { x, y, .. } => {
                (*x, *y) = self.place(*x, *y)?;
            }
            Line::Drag { x1, y1, x2, y2 } => {
                (*x1, *y1) = self.place(*x1, *y1)?;
                (*x2, *y2) = self.place(*x2, *y2)?;
            }
            _ => {}
        }
        Ok(line)
    }
}

/// Without bullets, numbers, code marks and `click(10, 20)` brackets.
fn clean(line: &str) -> String {
    let mut s = line.trim();
    let bullet = s.trim_start_matches(['-', '*', '•', '>', '`']).trim_start();
    let digits = s.trim_start_matches(|c: char| c.is_ascii_digit());
    if digits.len() < s.len() && digits.starts_with(['.', ')']) && digits[1..].starts_with(' ') {
        s = digits[1..].trim_start();
    } else if bullet.len() < s.len() {
        s = bullet;
    }
    let mut s = s.trim_end_matches('`').trim().to_string();
    if let Some(open) = s.find('(')
        && s[..open].bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
        && open > 0
        && let Some(inner) = s[open + 1..].trim_end_matches(';').trim_end().strip_suffix(')')
    {
        s = format!("{} {inner}", &s[..open]);
    }
    // “text” as the whole argument; quotes inside it are the user's text.
    const SMART: [(char, &str); 5] = [('“', "\""), ('”', "\""), ('„', "\""), ('‘', "'"), ('’', "'")];
    let smart = |c: char| SMART.iter().find(|(q, _)| *q == c).map(|(_, plain)| *plain);
    let first = s.find(['"', '\'', '“', '”', '„', '‘', '’']);
    if let Some(i) = first
        && let Some(open) = s[i..].chars().next().and_then(smart)
        && let Some((j, last)) = s.char_indices().next_back()
        && j > i
        && (smart(last).is_some() || last == '"' || last == '\'')
    {
        let from = i + s[i..].chars().next().map_or(0, char::len_utf8);
        s = format!("{}{open}{}{open}", &s[..i], &s[from..j]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str, space: Space) -> (Vec<Parsed>, Vec<String>) {
        let mut p = LineParser::new([2000, 1000], space);
        let mut out: Vec<Parsed> = text.chars().flat_map(|c| p.feed(&c.to_string())).collect();
        out.extend(p.flush());
        (out, p.prose)
    }

    fn steps(text: &str) -> Vec<Step> {
        all(text, Space::Pixels)
            .0
            .into_iter()
            .map(|p| match p {
                Parsed::Step(_, s) => s,
                Parsed::Rejected(raw, why) => panic!("{raw}: {why}"),
            })
            .collect()
    }

    #[test]
    fn lines_come_out_whole_and_prose_is_kept_apart() {
        let (got, prose) = all(
            "```text\nI will press Save.\n1. press #2\n- click(10, 20)\nType the name into the box\ndone \"Saved\"",
            Space::Pixels,
        );
        let raws: Vec<_> = got
            .iter()
            .map(|p| match p {
                Parsed::Step(raw, _) => raw.as_str(),
                Parsed::Rejected(raw, _) => panic!("{raw}"),
            })
            .collect();
        assert_eq!(raws, ["press #2", "click 10, 20", "done \"Saved\""]);
        assert_eq!(prose.len(), 3, "{prose:?}");
    }

    #[test]
    fn the_grid_becomes_pixels() {
        let (got, _) = all(
            "click 500 500\nscroll 1000 0 0 300\ninspect 100 100 500 500",
            Space::Norm1000,
        );
        let Parsed::Step(raw, Step::Run(line)) = &got[0] else {
            panic!("{got:?}")
        };
        assert_eq!((raw.as_str(), line.point()), ("click 500 500", Some((1000, 500))));
        assert_eq!(
            got[1],
            Parsed::Step(
                "scroll 1000 0 0 300".into(),
                Step::Run(Line::Scroll {
                    x: 1998,
                    y: 0,
                    dx: 0,
                    dy: 300
                })
            )
        );
        assert!(matches!(got[2], Parsed::Step(_, Step::Inspect([200, 100, 1000, 500]))));
    }

    #[test]
    fn bad_places_are_rejected() {
        let (got, _) = all("click 2000 5\nclick 5\ninspect 1 1 0 5", Space::Pixels);
        assert!(got.iter().all(|p| matches!(p, Parsed::Rejected(..))), "{got:?}");
        assert_eq!(got.len(), 3);
    }

    #[test]
    fn curly_quotes_around_the_text_count_and_inside_it_stay() {
        let typed = |t: &str| Step::Run(Line::Type { text: t.into() });
        assert_eq!(
            steps("type “你好”\ntype \"他说“好”\"\nsay \"ok\""),
            [typed("你好"), typed("他说“好”"), Step::Say("ok".into())]
        );
    }
}
