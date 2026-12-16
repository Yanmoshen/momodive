//! Scrub credentials from text before it is shown.
//!
//! Servers sometimes echo the request in an error: the key in a query, an
//! `Authorization` header, or the bare key. Known keys and common token
//! shapes become `[redacted]`; the rest stays, so errors stay useful. Follows
//! Freefall's `redact.py`.

use std::sync::OnceLock;

use regex::{Captures, Regex};

const MARK: &str = "[redacted]";
/// Shorter values are no keys and would scrub ordinary words.
const MIN_SECRET: usize = 8;
/// Every caller shows a few hundred characters; the rest is dropped unread.
const MAX_SCAN: usize = 64 * 1024;

/// Pattern and what replaces it.
const PATTERNS: &[(&str, &str)] = &[
    // user:password@ in an address, up to the last @ of the word.
    (r"://\S*@", "://[redacted]@"),
    // Authorization: anything. A scheme cannot be told from the token.
    (r#"(?i)(authorization"?\s*[:=]\s*"?)[^\r\n"']+"#, "${1}[redacted]"),
    (r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=\-]{6,}", "${1} [redacted]"),
    // ?key=... and the signature of a signed address.
    (
        r#"(?i)([?&;](?:key|api[_-]?key|access[_-]?token|token|secret|sig|signature|x-amz-signature|x-amz-security-token|x-amz-credential|x-goog-signature|x-goog-credential)=)[^&\s"'<>]+"#,
        "${1}[redacted]",
    ),
    // api-key: ..., "api_key": "..."
    (
        r#"(?i)((?:x-goog-api-key|x-api-key|api[_-]?key|access[_-]?token)"?\s*[:=]\s*"?)[^\s"',;&}]{6,}"#,
        "${1}[redacted]",
    ),
    (
        r#"(?i)(\b(?:signature|accountkey|sharedaccesskey|sharedaccesssignature)"?\s*=\s*"?)[^\s"',;&}]{6,}"#,
        "${1}[redacted]",
    ),
    // Keys of OpenAI and others, Slack, Vercel, Google, and JWTs.
    (
        r"\b(?:sk-[A-Za-z0-9_\-]{8,}|xox[abposr]-[A-Za-z0-9\-]{8,}|vck_[A-Za-z0-9_\-]{16,}|AIza[0-9A-Za-z_\-]{30,}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,})",
        MARK,
    ),
];

/// `text` without `secrets` and without anything shaped like a key.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    static COMPILED: OnceLock<Vec<(Regex, &str)>> = OnceLock::new();
    let patterns = COMPILED.get_or_init(|| {
        let compile = |(p, with): &(&str, &'static str)| (Regex::new(p).expect("a constant pattern"), *with);
        PATTERNS.iter().map(compile).collect()
    });
    let mut text: String = text.chars().take(MAX_SCAN).collect();
    // Longest first: a short one may be the start of a longer one.
    let mut secrets: Vec<&&str> = secrets.iter().filter(|s| s.len() >= MIN_SECRET).collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in secrets {
        text = text.replace(*s, MARK);
    }
    for (pattern, with) in patterns {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    scrub_long_tokens(&text)
}

/// Keys of no known shape: a run of key characters with a long random piece,
/// a base64 secret, or a key with a `****` mask. Request and trace ids, which
/// a user quotes to support, stay.
fn scrub_long_tokens(text: &str) -> String {
    static RUN: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let run = RUN.get_or_init(|| Regex::new(r"[A-Za-z0-9_\-*+/=]{12,}").expect("a constant pattern"));
    let label = LABEL.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:request[\s_-]?id|cf[\s_-]?ray|trace[\s_-]?id|trace|correlation[\s_-]?id)["']?\s*(?:[:=]|is)?\s*["'`(]?\s*$"#,
        )
        .expect("a constant pattern")
    });
    run.replace_all(text, |c: &Captures| {
        let m = c.get(0).expect("the whole match");
        let token = m.as_str();
        let lower = token.to_ascii_lowercase();
        let keep = lower.starts_with("req_") || lower.starts_with("gen-") || label.is_match(&text[..m.start()]);
        let masked = token.contains("****") && token.contains(|c: char| c.is_ascii_alphanumeric());
        let random = token.split(['-', '_', '*', '+', '/', '=']).any(looks_random);
        if !keep && (masked || random || looks_base64(token)) {
            MARK.to_string()
        } else {
            token.to_string()
        }
    })
    .into_owned()
}

/// Long, letters and digits mixed, many different characters.
fn looks_random(piece: &str) -> bool {
    let digits = piece.bytes().filter(u8::is_ascii_digit).count();
    let letters = piece.bytes().filter(u8::is_ascii_alphabetic).count();
    let mut kinds: Vec<u8> = piece.bytes().collect();
    kinds.sort_unstable();
    kinds.dedup();
    piece.len() >= 16 && digits >= 2 && letters >= 2 && kinds.len() >= 10
}

/// One base64 secret rather than a path of words: the kind of character
/// changes often.
fn looks_base64(token: &str) -> bool {
    let compact: String = token.chars().filter(char::is_ascii_alphanumeric).collect();
    if !token.contains(['+', '/', '=']) || compact.len() < 20 || !looks_random(&compact) {
        return false;
    }
    let kind = |b: u8| (b.is_ascii_digit(), b.is_ascii_uppercase());
    let switches = compact
        .as_bytes()
        .windows(2)
        .filter(|w| kind(w[0]) != kind(w[1]))
        .count();
    switches * 10 >= compact.len() * 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_go_and_the_message_stays() {
        let key = "plain-words-key";
        for (text, gone) in [
            ("bad key plain-words-key here", key),
            ("Authorization: Token abcdef123456", "abcdef123456"),
            ("sent Bearer abcdef.ghijkl", "abcdef.ghijkl"),
            ("GET /v1?key=abc123&x=1", "abc123"),
            ("proxy http://me:pa/ss@host:80 failed", "pa/ss"),
            ("Incorrect API key provided: sk-abcdefgh1234", "sk-abcdefgh1234"),
            ("key gsk_ab12****************wxyz", "wxyz"),
            ("got 9f8A7b6C5d4E3f2A1b0C9d8E", "9f8A7b6C5d4E3f2A1b0C9d8E"),
        ] {
            let out = redact(text, &[key]);
            assert!(!out.contains(gone) && out.contains(MARK), "{text} -> {out}");
        }
        for text in [
            "model google/gemini-3.1-flash-lite-preview-2026 not found (404)",
            "request id: 8f1a2b3c4d5e6f708f1a2b3c4d5e6f70",
            "rate limit reached, retry in 20 seconds (rate_limit_exceeded)",
        ] {
            assert_eq!(redact(text, &[key]), text);
        }
    }
}
