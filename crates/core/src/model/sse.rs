//! Server-sent events with one JSON object each, as `/chat/completions`
//! streams them. Follows `sse_json` in Freefall's `providers/_http.py`.

use serde_json::Value;

/// A line longer than this is not a chat chunk; the rest of it is dropped.
const MAX_LINE: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub struct Sse {
    line: Vec<u8>,
    /// `data:` lines of an event that is not complete yet.
    pending: Vec<String>,
    /// `[DONE]` arrived: nothing after it counts.
    pub done: bool,
}

impl Sse {
    /// The events completed by these bytes.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        for &b in data {
            if self.done {
                break;
            }
            if b == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.end_line(&line, &mut out);
            } else if self.line.len() < MAX_LINE {
                self.line.push(b);
            }
        }
        out
    }

    /// What was left when the body ended without a final blank line.
    pub fn finish(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        if !self.done {
            let line = std::mem::take(&mut self.line);
            self.end_line(&line, &mut out);
            self.end_event(&mut out);
        }
        out
    }

    fn end_line(&mut self, line: &[u8], out: &mut Vec<Value>) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            return self.end_event(out);
        }
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return;
        };
        if data == "[DONE]" {
            self.end_event(out);
            self.done = true;
        } else if !data.is_empty() {
            if self.pending.is_empty() {
                // Some servers leave out the blank line between whole objects.
                match serde_json::from_str(data) {
                    Ok(v) => return push(v, out),
                    // Only a cut-off object can go on in the next line.
                    Err(e) if !e.is_eof() => return,
                    Err(_) => {}
                }
            }
            self.pending.push(data.to_string());
        }
    }

    fn end_event(&mut self, out: &mut Vec<Value>) {
        let raw = std::mem::take(&mut self.pending).join("\n");
        if let Ok(v) = serde_json::from_str(&raw) {
            push(v, out);
        }
    }
}

fn push(v: Value, out: &mut Vec<Value>) {
    if v.is_object() {
        out.push(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_come_out_whole_however_the_bytes_are_cut() {
        let body =
            "data: {\"a\": \"é\"}\r\n\r\n: ping\n\ndata: {\"b\":\ndata: 2}\n\ndata: {\"c\":3}\ndata: {\"d\":4}\n\n\
                    data: [DONE]\n\ndata: {\"e\":5}\n\n"
                .as_bytes();
        for size in [1, 3, body.len()] {
            let mut sse = Sse::default();
            let mut got = Vec::new();
            for part in body.chunks(size) {
                got.extend(sse.feed(part));
            }
            got.extend(sse.finish());
            assert_eq!(
                got,
                [json!({"a": "é"}), json!({"b": 2}), json!({"c": 3}), json!({"d": 4})]
            );
        }
        let mut sse = Sse::default();
        assert!(sse.feed(b"data: {\"last\":1}").is_empty());
        assert_eq!(sse.finish(), [json!({"last": 1})]);
    }
}
