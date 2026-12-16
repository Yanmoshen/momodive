//! Key names against Python's `freefall/act/keys.py`, as Freefall checks them.
//!
//! `fixtures/freefall_keys.json` holds the `keys` and `single_keys` sections
//! of Freefall's `clients/brain/lines/tests/fixtures/lines_cases.json`
//! (commit 30085234): every key name and combo the Python suite used, with
//! Python's answer for macOS and for Windows key reading, and
//! `normalize_key` of every single code point. The check follows
//! `key_names_match_python` in Freefall's `lines/tests/parity.rs`.
//!
//! The rest of that fixture tests Freefall's own line grammar (`parse_line`,
//! `LineParser`, the act planner). momodive's grammar is a different one, so
//! those cases do not apply.

use std::path::PathBuf;

use momodive_core::keynames::{normalize_key, parse_combo};
use serde_json::{Value, json};

fn fixture() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/freefall_keys.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn key_names_and_combos_match_python() {
    let f = fixture();
    let cases = f["keys"].as_array().unwrap();
    assert!(cases.len() > 1_000, "key cases too few: {}", cases.len());
    let mut diffs = vec![];
    for k in cases {
        let s = k[1].as_str().unwrap();
        for (windows, want) in [(false, &k[2]), (true, &k[3])] {
            let got = if k[0] == "key" {
                json!(normalize_key(s, windows))
            } else {
                json!(parse_combo(s, windows))
            };
            if got != *want {
                diffs.push(format!("{} {s:?} windows={windows}: rust {got} python {want}", k[0]));
            }
        }
    }
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs[..diffs.len().min(60)].join("\n")
    );
}

#[test]
fn every_single_code_point_names_the_key_python_does() {
    let f = fixture();
    let single = f["single_keys"].as_object().unwrap();
    let mut diffs = vec![];
    for cp in 0..=0x10FFFFu32 {
        let Some(ch) = char::from_u32(cp) else { continue };
        let got = normalize_key(&ch.to_string(), false);
        let want = single.get(&cp.to_string()).and_then(Value::as_str);
        if got.as_deref() != want {
            diffs.push(format!("U+{cp:04X}: rust {got:?} python {want:?}"));
        }
    }
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs[..diffs.len().min(60)].join("\n")
    );
}
