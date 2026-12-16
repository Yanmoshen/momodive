//! Run each streamed line once. Translated from Freefall's
//! `brain/stream_guard.py`.
//!
//! A planner's reply reaches the brain as text deltas, and the brain runs each
//! command line as soon as it is complete. Transports can hand over the same
//! text twice: a chunk delivered again, chunks out of order, a reconnect or a
//! retried turn that starts the reply over. Without a guard the parser would
//! see `click 10 20` twice and click twice.
//!
//! A provider that can see repeats hands over [`Delta::At`]: text plus its
//! offset in the reply and the attempt it belongs to. [`StreamGuard`] turns
//! them back into the reply's text, in order and once:
//!
//! - a chunk the brain already has (same offset, same text) is dropped;
//! - a chunk that arrives ahead of a gap waits until the gap is filled;
//! - a new attempt passes on only the text beyond what already ran, after
//!   checking that it starts with that text. A new attempt that disagrees
//!   with lines that already ran is a different plan: the guard says so
//!   (`diverged`) and the turn stops, so the planner looks at the screen
//!   again instead of running half of two plans.
//!
//! Plain [`Delta::Text`] carries no position and passes through unchanged: the
//! model may write the same line twice on purpose (scroll down, then scroll
//! down).
//!
//! Offsets count characters, as Python's do.

use std::collections::BTreeMap;

/// Chunks waiting for a gap; beyond this the stream is broken.
pub const MAX_PENDING: usize = 256;

const DIFFERENT: &str = "the same part of the reply arrived with different text";
const STARTED_OVER: &str = "the model started its reply over with different lines";

pub enum Delta<'a> {
    Text(&'a str),
    At { text: &'a str, offset: i64, attempt: u32 },
}

#[derive(Default)]
pub struct StreamGuard {
    /// What was passed on: the reply as the parser sees it.
    text: Vec<char>,
    attempt: u32,
    /// This attempt's text, contiguous from offset 0.
    got: Vec<char>,
    /// Offset -> text, ahead of a gap.
    pending: BTreeMap<usize, Vec<char>>,
    /// Chunks dropped as already seen.
    pub repeats: u32,
    /// Chunks that waited for an earlier one.
    pub reordered: u32,
    /// Attempts after the first.
    pub restarts: u32,
    /// Why the stream cannot be trusted.
    pub diverged: Option<&'static str>,
}

impl StreamGuard {
    /// Chunks still waiting for a gap that was never filled.
    pub fn missing(&self) -> usize {
        self.pending.len()
    }

    /// The new text to pass on ("" when the chunk adds nothing yet).
    pub fn feed(&mut self, chunk: Delta) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        let (s, o, attempt) = match chunk {
            Delta::Text(t) => {
                self.got.extend(t.chars());
                return self.emit();
            }
            Delta::At { text, offset, attempt } => (text, offset, attempt),
        };
        if attempt < self.attempt {
            self.repeats += 1; // a late chunk from an attempt that was replaced
            return String::new();
        }
        if attempt > self.attempt {
            self.attempt = attempt;
            self.restarts += 1;
            self.got.clear();
            self.pending.clear();
        }
        if o < 0 {
            return self.stop("a chunk with a negative offset");
        }
        let o = o as usize;
        let s: Vec<char> = s.chars().collect();
        let end = o + s.len();
        let have = self.got.len();
        if end <= have {
            if self.got[o..end] != s[..] {
                return self.stop(DIFFERENT);
            }
            self.repeats += 1;
            return String::new();
        }
        if o > have {
            if let Some(p) = self.pending.get(&o) {
                if *p != s {
                    return self.stop(DIFFERENT);
                }
                self.repeats += 1;
                return String::new();
            }
            if self.pending.len() >= MAX_PENDING {
                return self.stop("too many chunks out of order");
            }
            self.pending.insert(o, s);
            self.reordered += 1;
            return String::new();
        }
        if self.got[o..] != s[..have - o] {
            return self.stop(DIFFERENT);
        }
        self.got.extend_from_slice(&s[have - o..]);
        self.drain();
        self.emit()
    }

    fn drain(&mut self) {
        while !self.pending.is_empty() {
            let have = self.got.len();
            let ready: Vec<usize> = self.pending.keys().copied().filter(|&o| o <= have).collect();
            if ready.is_empty() {
                return;
            }
            for o in ready {
                let s = self.pending.remove(&o).unwrap_or_default();
                let n = self.got.len();
                if o + s.len() <= n {
                    if self.got[o..o + s.len()] != s[..] {
                        self.stop(DIFFERENT);
                        return;
                    }
                    continue;
                }
                if self.got[o..] != s[..n - o] {
                    self.stop(DIFFERENT);
                    return;
                }
                self.got.extend_from_slice(&s[n - o..]);
            }
        }
    }

    /// The part of this attempt beyond what already ran, once this attempt
    /// agrees with everything that ran.
    fn emit(&mut self) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        let n = self.text.len();
        if self.got.len() <= n {
            if self.text[..self.got.len()] != self.got[..] {
                return self.stop(STARTED_OVER);
            }
            return String::new();
        }
        if self.got[..n] != self.text[..] {
            return self.stop(STARTED_OVER);
        }
        let new = &self.got[n..];
        self.text.extend_from_slice(new);
        new.iter().collect()
    }

    fn stop(&mut self, why: &'static str) -> String {
        self.diverged = Some(why);
        self.pending.clear();
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, offset: i64, attempt: u32) -> Delta<'_> {
        Delta::At { text, offset, attempt }
    }

    #[test]
    fn repeats_and_gaps_come_out_once_and_in_order() {
        let mut g = StreamGuard::default();
        assert_eq!(g.feed(at("click 1 2\n", 0, 0)), "click 1 2\n");
        assert_eq!(g.feed(at("click 1 2\n", 0, 0)), "");
        assert_eq!(g.feed(at("done\n", 17, 0)), "");
        assert_eq!(g.missing(), 1);
        assert_eq!(g.feed(at("wait 0\n", 10, 0)), "wait 0\ndone\n");
        assert_eq!(g.missing(), 0);
        assert_eq!(g.feed(at("done\n", 17, 0)), "");
        assert_eq!((g.repeats, g.reordered, g.diverged), (2, 1, None));
    }

    #[test]
    fn a_new_attempt_must_agree_with_what_ran() {
        let mut g = StreamGuard::default();
        assert_eq!(g.feed(at("press a\n", 0, 0)), "press a\n");
        assert_eq!(g.feed(at("press a\npress b\n", 0, 1)), "press b\n");
        assert_eq!(g.feed(at("press c\n", 0, 2)), "");
        assert_eq!(g.diverged, Some(STARTED_OVER));
        let mut plain = StreamGuard::default();
        assert_eq!(plain.feed(Delta::Text("a")), "a");
        assert_eq!(plain.feed(Delta::Text("a")), "a");
    }
}
