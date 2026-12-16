//! Python `str` operations the key names and deny patterns rely on, with
//! Python's character tables.

use super::pyclass::{LOWERED, SPACE_RANGES};

fn in_ranges(ranges: &[(u32, u32)], c: char) -> bool {
    let cp = c as u32;
    ranges
        .binary_search_by(|&(a, b)| {
            if cp < a {
                std::cmp::Ordering::Greater
            } else if cp > b {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// `c.isspace()`: what `str.strip()` and `str.split()` remove.
fn is_space(c: char) -> bool {
    in_ranges(SPACE_RANGES, c)
}

/// `s.strip()`.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `len(s)`.
pub fn len(s: &str) -> usize {
    s.chars().count()
}

/// `s.lower()`.
///
/// Rust's `to_lowercase` reads a newer Unicode than the brain's Python
/// 3.13 (Unicode 15.1) and also lowers letters Python does not know
/// (U+1C89 since Unicode 16). Those stay as they are (`LOWERED` lists what
/// Python lowers), and each run between them is lowered by Rust, whose
/// mappings agree with Python's on every letter Python knows.
///
/// Final sigma: Rust decides between σ and ς from its own tables of cased
/// and case-ignorable characters. Next to a character new in Unicode 16 or
/// later (one Python does not know, such as a new combining mark), Rust can
/// choose the other form than Python. No key name holds a sigma.
pub fn lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if !in_ranges(LOWERED, c) && !c.to_lowercase().eq([c]) {
            out.push_str(&s[start..i].to_lowercase());
            out.push(c);
            start = i + c.len_utf8();
        }
    }
    out.push_str(&s[start..].to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_like_python() {
        // U+1C89 is a capital only since Unicode 16; Python 3.13 (Unicode
        // 15.1) leaves it.
        assert_eq!(lower("A\u{1c89}B"), "a\u{1c89}b");
        assert_eq!(lower("\u{130}"), "i\u{307}");
        assert_eq!(lower("A\u{3a3}"), "a\u{3c2}");
        assert_eq!(lower("\u{3a3}A"), "\u{3c3}a");
        assert_eq!(lower("\u{212a}"), "k");
        assert_eq!(lower("CMD"), "cmd");
    }
}
