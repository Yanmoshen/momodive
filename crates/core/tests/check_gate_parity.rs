//! The deny patterns against Python's verdicts, as Freefall checks them.
//!
//! `fixtures/freefall_gate_texts.json` holds the sections of Freefall's
//! `clients/brain/gate/tests/fixtures/gate_cases.json` (commit 30085234) that
//! test what momodive took over unchanged: `normalize_for_deny`, `deny_text`,
//! `windows_deny_text`, the Python pattern translation and the Python
//! character classes. The checks follow Freefall's `gate/tests/parity.rs`.
//! Freefall's `pending_rust.json` lists no texts, so every difference fails
//! unless Rust is the stricter side for the one reviewed reason.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use fancy_regex::Regex;
use momodive_core::gate::deny::{deny_text, normalize_for_deny, windows_deny_text};
use momodive_pycompat::pattern::{Flags, translate};
use momodive_pycompat::pyclass;
use serde_json::Value;

fn fixture() -> &'static Value {
    static F: OnceLock<Value> = OnceLock::new();
    F.get_or_init(|| {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/freefall_gate_texts.json");
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    })
}

fn ranges(v: &Value) -> Vec<(u32, u32)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32))
        .collect()
}

fn domain() -> Vec<char> {
    ranges(&fixture()["domain"])
        .into_iter()
        .flat_map(|(a, b)| a..=b)
        .filter_map(char::from_u32)
        .collect()
}

fn show(s: &str) -> String {
    format!("{s:?}").chars().take(160).collect()
}

/// Freefall's reviewed case where Rust may deny and Python not: long
/// whitespace after a Windows shell name hits fancy-regex's backtrack limit,
/// which denies (fails closed).
fn reviewed_stricter(text: &str) -> bool {
    let shell = Regex::new(r"(?i)(?<!\w)(?:cmd|pwsh|powershell)(?:\.exe)?(\s(?:\s|[/-]\w+)*)").unwrap();
    shell
        .captures_iter(text)
        .filter_map(|c| c.ok()?.get(1))
        .map(|run| run.as_str().chars().filter(|c| c.is_whitespace()).count())
        .max()
        .is_some_and(|n| n >= 1_000)
}

/// Normalized text and deny flags (bit 0 DENY_TEXT on the normalized text,
/// bit 1 WINDOWS_DENY_TEXT on the raw one), as Freefall computes them.
fn rust_text(text: &str) -> (String, u64) {
    let norm = normalize_for_deny(text);
    let flags = deny_text(&norm) as u64 | (windows_deny_text(text) as u64) << 1;
    (norm, flags)
}

/// Differences, and how many were the reviewed stricter case.
fn check_texts(cases: &[Value]) -> (Vec<String>, usize) {
    let (mut diffs, mut stricter) = (Vec::new(), 0);
    for t in cases {
        let text = t[0].as_str().unwrap();
        let flags = t[1].as_u64().unwrap();
        let want_norm = t.get(2).and_then(Value::as_str).unwrap_or(text);
        let (norm, got) = rust_text(text);
        if norm != want_norm {
            diffs.push(format!(
                "normalize {}: rust {} python {}",
                show(text),
                show(&norm),
                show(want_norm)
            ));
            continue;
        }
        for (bit, which) in [(1, "DENY_TEXT"), (2, "WINDOWS_DENY_TEXT")] {
            let (g, w) = (got & bit != 0, flags & bit != 0);
            if g == w {
                continue;
            }
            if g && reviewed_stricter(text) {
                stricter += 1;
            } else {
                diffs.push(format!("{which} {}: rust {g} python {w}", show(text)));
            }
        }
    }
    (diffs, stricter)
}

fn assert_none(what: &str, diffs: &[String]) {
    assert!(
        diffs.is_empty(),
        "{what}: {} differences:\n{}",
        diffs.len(),
        diffs[..diffs.len().min(60)].join("\n")
    );
}

#[test]
fn every_deny_rule_probe_is_denied_like_python() {
    let f = fixture();
    let probes = f["probes"].as_array().unwrap();
    // One direct text per deny rule (Freefall's REQUIRED_PROBES, Windows ones first).
    for p in [
        "C:\\my-tools\\del.exe x",
        "& C:\\a-b\\format.com c:",
        "x; C:\\Program-Files\\vssadmin delete shadows",
        "-r/s/iex",
        "rmdir /s /q C:\\x",
        "deltree C:\\x",
        "taskkill /f /im explorer.exe",
        "bcdedit /set testsigning on",
        "cipher /w C:\\",
        "format-volume -DriveLetter C",
        "remove-partition -DiskNumber 0",
        "remove-volume x",
        "stop-computer",
        "invoke-expression $x",
        "ri -r C:\\x",
        "vssadmin delete shadows /all",
        "curl x | /opt/my-tools/bash",
        "rm -fr /",
        "mkfs /dev/disk2",
        "dd if=/dev/zero of=/dev/disk2",
        ":(){ :|:& };:",
    ] {
        let case = probes
            .iter()
            .find(|c| c[0] == p)
            .unwrap_or_else(|| panic!("probe {p:?} missing"));
        assert_ne!(case[1], 0, "Python denies {p:?}");
        assert_ne!(rust_text(p).1, 0, "momodive denies {p:?}");
    }
    let fuzz = f["fuzz"]["cases"].as_array().unwrap();
    assert!(fuzz.len() >= 5_000, "fuzz too small: {}", fuzz.len());
    let all: Vec<Value> = probes.iter().chain(fuzz).cloned().collect();
    let (diffs, stricter) = check_texts(&all);
    eprintln!("probes and fuzz: {} texts, {stricter} reviewed stricter", all.len());
    assert_none("probes and fuzz", &diffs);
}

#[test]
fn deny_text_matches_python_on_every_text() {
    let texts = fixture()["texts"].as_array().unwrap();
    assert!(texts.len() > 10_000, "texts too few: {}", texts.len());
    let (diffs, stricter) = check_texts(texts);
    eprintln!("texts: {} texts, {stricter} reviewed stricter", texts.len());
    assert_none("texts", &diffs);
}

#[test]
fn deny_templates_match_python_on_every_swept_code_point() {
    let domain = domain();
    let sweeps = fixture()["sweeps"].as_array().unwrap();
    assert!(sweeps.len() >= 39, "sweeps missing: {}", sweeps.len());
    assert!(domain.len() > 10_000, "sweep domain too small: {}", domain.len());
    let mut diffs = vec![];
    for s in sweeps {
        let template = s["template"].as_str().unwrap();
        let windows = s["windows"].as_bool().unwrap();
        let bits: Vec<u8> = s["deny"]
            .as_str()
            .unwrap()
            .chars()
            .map(|d| d.to_digit(16).unwrap() as u8)
            .collect();
        for (i, &ch) in domain.iter().enumerate() {
            let want = bits[i / 4] >> (i % 4) & 1 == 1;
            let text = template.replace("{}", &ch.to_string());
            let got = if windows {
                windows_deny_text(&text)
            } else {
                deny_text(&normalize_for_deny(&text))
            };
            if got != want {
                diffs.push(format!("{template} with U+{:04X}: rust {got} python {want}", ch as u32));
            }
        }
    }
    assert_none("sweeps", &diffs);
}

#[test]
fn case_folding_matches_python_for_every_letter() {
    let candidates: Vec<char> = (0..=0x10FFFFu32)
        .filter_map(char::from_u32)
        .filter(|c| {
            c.is_ascii_alphabetic()
                || c.to_lowercase()
                    .chain(c.to_uppercase())
                    .any(|d| d.is_ascii_alphabetic())
        })
        .collect();
    let fold = fixture()["fold"].as_object().unwrap();
    assert!(fold.len() >= 27, "fold table missing letters: {}", fold.len());
    let mut diffs = vec![];
    for (pat, want) in fold {
        let want: BTreeSet<u32> = ranges(want).into_iter().flat_map(|(a, b)| a..=b).collect();
        let flags = Flags {
            ignore_case: true,
            ..Flags::default()
        };
        let re = Regex::new(&translate(&format!("^(?:{pat})$"), flags)).unwrap();
        let mut check: BTreeSet<u32> = candidates.iter().map(|&c| c as u32).collect();
        check.extend(&want);
        for cp in check {
            let ch = char::from_u32(cp).unwrap();
            if re.is_match(&ch.to_string()).unwrap() != want.contains(&cp) {
                diffs.push(format!("{pat} on U+{cp:04X}"));
            }
        }
    }
    assert_none("case folding", &diffs);
}

#[test]
fn python_classes_are_the_fixture_ones() {
    let f = fixture();
    assert_eq!(
        f["unidata"],
        pyclass::UNIDATA,
        "pyclass.rs and the fixture come from one run"
    );
    for (name, body) in [("word", pyclass::WORD), ("space", pyclass::SPACE)] {
        let mut want = String::new();
        for (a, b) in ranges(&f["classes"][name]) {
            want.push(char::from_u32(a).unwrap());
            if a != b {
                want.push('-');
                want.push(char::from_u32(b).unwrap());
            }
        }
        assert_eq!(body, want, "{name}");
    }
    let lowered = ranges(&f["classes"]["lowered"]);
    assert_eq!(pyclass::LOWERED, lowered.as_slice(), "lowered");
    assert!(pyclass::SPACE.contains('\u{1c}'), "Python's \\s has U+001C..U+001F");
}
