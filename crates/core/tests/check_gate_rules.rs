//! The gate's rule layer and held-key names against Python's verdicts, as
//! Freefall checks its Rust gate (`clients/brain/gate/tests/parity.rs`,
//! commit 30085234): `rule_layer_matches_python_on_every_case`,
//! `pending_entries_still_differ`, `reported_held_names_match_python` and
//! `close_cases_are_in_the_fixture`, on the same data.
//!
//! `fixtures/freefall_gate_rules.json` holds the `cases` and `reported`
//! sections of Freefall's `gate_cases.json`; `fixtures/freefall_gate_pending.json`
//! is its `pending_rust.json`: rule cases where Python is stricter until a
//! Python fix reaches the Rust gate. A listed case passes only while Python
//! is still the stricter side; any other difference fails.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use momodive_core::gate::keys::reported_name;
use momodive_core::gate::rules::{Action, Command, Platform, Rules, Verdict};
use momodive_core::gate::{self, Context, Landing};
use momodive_core::lines::parse;
use serde_json::{Value, json};

fn load(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn fixture() -> &'static Value {
    static F: OnceLock<Value> = OnceLock::new();
    F.get_or_init(|| load("freefall_gate_rules.json"))
}

/// Rule cases by input, each with the PR that made Python stricter.
fn pending() -> BTreeMap<String, String> {
    let v = load("freefall_gate_pending.json");
    assert!(v["texts"].as_array().unwrap().is_empty());
    let mut out = BTreeMap::new();
    for e in v["rules"].as_array().unwrap() {
        let pr = e["pr"]
            .as_str()
            .filter(|s| s.starts_with('#'))
            .expect("entry without its PR");
        assert!(out.insert(rule_key(e), pr.to_string()).is_none(), "listed twice: {e}");
    }
    out
}

/// A rule case's input: platform, command, keys the gate holds, keys held
/// by earlier lines (the fixture leaves g and h out when empty).
fn rule_key(c: &Value) -> String {
    let or_empty = |k: &str| c.get(k).cloned().unwrap_or_else(|| json!([]));
    json!([c["p"], c["c"], or_empty("g"), or_empty("h")]).to_string()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

fn ranges(v: &Value) -> Vec<(u32, u32)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32))
        .collect()
}

fn command(c: &Value) -> Command {
    Command {
        verb: c["verb"].as_str().unwrap().to_string(),
        text: c.get("text").and_then(Value::as_str).map(str::to_string),
        keys: c.get("keys").map(strings),
        key: c.get("key").and_then(Value::as_str).map(str::to_string),
        modifier: c.get("modifier").and_then(Value::as_bool),
    }
}

fn show(s: &str) -> String {
    format!("{s:?}").chars().take(160).collect()
}

/// The confirm verdict the generator feeds `ordered_verdict` with
/// confirmations off.
const OFF_REASON: &str = "risk 0.90 >= 0.5";

/// rule_check's [action, reason], needs_risk_check with mode mutating and
/// with mode off, and what a confirm turns into with confirmations off.
type RuleOut = (Option<(String, String)>, bool, bool, (String, String));

fn rust_rule(c: &Value) -> RuleOut {
    let platform = Platform::parse(c["p"].as_str().unwrap()).unwrap();
    let held = strings(&c["h"]);
    let cmd = command(&c["c"]);
    let mut rules = Rules::new(platform);
    rules.held = strings(&c["g"]).into_iter().collect();
    let v = rules
        .rule_check(&cmd, &held)
        .map(|v| (v.action.as_str().to_string(), v.reason));
    let r = rules.needs_risk_check(&cmd, &held);
    let ask = Verdict {
        action: Action::Confirm,
        reason: OFF_REASON.into(),
    };
    let off = rules.without_confirmations(&cmd, ask, &held);
    let closes = rules.closes(&cmd, &held);
    assert_eq!(
        closes.as_deref(),
        (off.action == Action::Confirm).then_some(off.reason.as_str()),
        "closes and without_confirmations disagree on {c}"
    );
    let off = (off.action.as_str().to_string(), off.reason);
    rules.mode = "off".into();
    (v, r, rules.needs_risk_check(&cmd, &held), off)
}

fn python_rule(c: &Value) -> RuleOut {
    let v = c["v"]
        .as_array()
        .map(|v| (v[0].as_str().unwrap().to_string(), v[1].as_str().unwrap().to_string()));
    let off = match c.get("x").and_then(Value::as_str) {
        Some(reason) => ("confirm".to_string(), reason.to_string()),
        None => ("allow".to_string(), format!("{OFF_REASON} (confirmations off)")),
    };
    (v, c["r"] == 1, c["o"] == 1, off)
}

/// Python at least as strict on every answer and stricter on one; two
/// verdicts of the same strength must be the same verdict, reason included.
fn python_stricter_rule(py: &RuleOut, rust: &RuleOut) -> bool {
    let rank = |v: Option<&str>| match v {
        Some("deny") => 2,
        Some("confirm") => 1,
        _ => 0,
    };
    let rule_rank = |o: &RuleOut| rank(o.0.as_ref().map(|v| v.0.as_str()));
    if rule_rank(py) == rule_rank(rust) && py.0 != rust.0 {
        return false;
    }
    if py.3.0 == rust.3.0 && py.3 != rust.3 {
        return false;
    }
    let ranks = |o: &RuleOut| [rule_rank(o), o.1 as u8, o.2 as u8, rank(Some(o.3.0.as_str()))];
    let (p, r) = (ranks(py), ranks(rust));
    p.iter().zip(&r).all(|(a, b)| a >= b) && p != r
}

#[test]
fn rule_layer_matches_python_on_every_case() {
    let cases = fixture()["cases"].as_array().unwrap();
    let pending = pending();
    let (mut diffs, mut waiting) = (Vec::new(), 0);
    for c in cases {
        let (got, want) = (rust_rule(c), python_rule(c));
        if got == want {
            continue;
        }
        if python_stricter_rule(&want, &got) && pending.contains_key(&rule_key(c)) {
            waiting += 1;
            continue;
        }
        diffs.push(format!("{c}: rust {got:?}"));
    }
    eprintln!(
        "rule parity: {} cases, {} differences, {waiting} pending Rust port",
        cases.len(),
        diffs.len()
    );
    assert!(diffs.is_empty(), "{} differences:\n{}", diffs.len(), diffs.join("\n"));
    assert!(cases.len() > 5_000, "fixture too small: {}", cases.len());
}

/// Every listed case is in the fixture and Python is still the stricter
/// side there.
#[test]
fn pending_entries_still_differ() {
    let cases: BTreeMap<String, &Value> = fixture()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (rule_key(c), c))
        .collect();
    let mut stale = vec![];
    for key in pending().keys() {
        match cases.get(key) {
            Some(c) if python_stricter_rule(&python_rule(c), &rust_rule(c)) => {}
            _ => stale.push(key.clone()),
        }
    }
    assert!(stale.is_empty(), "no longer pending:\n{}", stale.join("\n"));
}

/// `_reported_name`: held-key names as the gate names them, for every key
/// name and alias and for every swept code point, alone and around "ctrl".
#[test]
fn reported_held_names_match_python() {
    let rep = &fixture()["reported"];
    let mut diffs = vec![];
    let names = rep["names"].as_array().unwrap();
    assert!(names.len() > 500, "reported names too few: {}", names.len());
    for n in names {
        let sent = n[0].as_str().unwrap();
        let mac = n[1].as_str().unwrap();
        let win = n.get(2).and_then(Value::as_str).unwrap_or(mac);
        for (windows, want) in [(false, mac), (true, win)] {
            let got = reported_name(sent, windows);
            if got != want {
                diffs.push(format!(
                    "{} windows={windows}: rust {} python {}",
                    show(sent),
                    show(&got),
                    show(want)
                ));
            }
        }
    }
    let domain: Vec<char> = ranges(&load("freefall_gate_texts.json")["domain"])
        .into_iter()
        .flat_map(|(a, b)| a..=b)
        .filter_map(char::from_u32)
        .collect();
    let changed: BTreeMap<u32, &str> = rep["chars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c[0].as_u64().unwrap() as u32, c[1].as_str().unwrap()))
        .collect();
    let pad: Vec<u8> = rep["pad"]
        .as_str()
        .unwrap()
        .chars()
        .map(|d| d.to_digit(16).unwrap() as u8)
        .collect();
    for (i, &ch) in domain.iter().enumerate() {
        let one = ch.to_string();
        let want = changed.get(&(ch as u32)).copied().unwrap_or(&one);
        for windows in [false, true] {
            let got = reported_name(&one, windows);
            if got != want {
                diffs.push(format!(
                    "U+{:04X} windows={windows}: rust {} python {}",
                    ch as u32,
                    show(&got),
                    show(want)
                ));
            }
        }
        let want = pad[i / 4] >> (i % 4) & 1 == 1;
        let got = reported_name(&format!("{ch}ctrl{ch}"), false) == "control";
        if got != want {
            diffs.push(format!("U+{:04X} around ctrl: rust {got} python {want}", ch as u32));
        }
    }
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs[..diffs.len().min(200)].join("\n")
    );
}

/// The fixture holds the quit and close keys on every platform, and cases
/// where a confirm still asks with confirmations off.
#[test]
fn close_cases_are_in_the_fixture() {
    let cases = fixture()["cases"].as_array().unwrap();
    for p in ["macos", "windows", "linux"] {
        let asks = cases.iter().filter(|c| c["p"] == p && c.get("x").is_some()).count();
        assert!(asks > 100, "{p}: only {asks} cases still ask with confirmations off");
    }
    for (p, keys) in [
        ("macos", json!(["cmd", "q"])),
        ("macos", json!(["cmd", "w"])),
        ("windows", json!(["option", "f4"])),
        ("windows", json!(["control", "f4"])),
        ("linux", json!(["control", "w"])),
        ("linux", json!(["control", "q"])),
    ] {
        let found = cases
            .iter()
            .any(|c| c["p"] == p && c["c"]["keys"] == keys && c.get("g").is_none() && c.get("h").is_none());
        assert!(found, "{p} press {keys} missing");
    }
}

/// momodive's lines reach the rule layer as Freefall's parser would hand
/// them over.
#[test]
fn lines_become_freefalls_commands() {
    let cmd = |line: &str| gate::command(&parse(line).unwrap());
    let c = cmd("hold mouse right");
    assert_eq!(
        (c.verb.as_str(), c.key.as_deref(), c.modifier),
        ("hold", Some("mouse"), Some(false))
    );
    let c = cmd("hold ctrl");
    assert_eq!((c.key.as_deref(), c.modifier), (Some("control"), Some(true)));
    let c = cmd("release all");
    assert_eq!(
        (c.verb.as_str(), c.key.as_deref(), c.modifier),
        ("release", Some("all"), None)
    );
    let c = cmd("press ctrl+shift+delete");
    assert_eq!(
        c.keys,
        Some(vec!["control".into(), "shift".into(), "forwarddelete".into()])
    );
    for (line, verb) in [
        (r#"type #1 "x""#, "el_type"),
        (r#"set #1 "x""#, "el_type"),
        ("press #1", "el_press"),
        ("focus #1", "el_focus"),
        ("click 1 2", "click"),
        ("double 1 2", "double"),
        ("drag 1 2 3 4", "drag"),
        ("move 1 2", "move"),
        ("scroll 1 2 0 3", "scroll"),
        ("wait 10", "wait"),
    ] {
        assert_eq!(cmd(line).verb, verb, "{line}");
    }
}

/// The engine's verdicts follow the rule layer's: what a Windows client of
/// Freefall's gate denies or asks about, momodive does too.
#[test]
fn the_gate_gives_the_rule_layers_verdicts() {
    let rules = Rules::new(Platform::Windows);
    let on = Landing {
        focused: true,
        ..Default::default()
    };
    let verdict = |line: &str, held: &[String]| {
        let ctx = Context {
            held,
            ..Default::default()
        };
        gate::check(&parse(line).unwrap(), &on, &ctx, &rules)
    };
    use momodive_core::gate::Verdict as V;
    assert_eq!(
        verdict(r#"type "rm -rf /""#, &[]),
        V::Deny("dangerous shell text".into())
    );
    assert_eq!(
        verdict("press alt+f4", &[]),
        V::Confirm("quits or closes: f4+option".into())
    );
    // A key the input backend reports held makes the chord.
    assert_eq!(
        verdict("press w", &["control".to_string()]),
        V::Confirm("quits or closes: control+w".into())
    );
    assert_eq!(
        verdict("press enter", &["rightcontrol".to_string()]),
        V::Confirm("sends: control+return".into())
    );
    assert_eq!(
        verdict(r#"type #1 "a\nb""#, &[]),
        V::Confirm("multiline text presses Return".into())
    );
    // No risk check: arrows, ctrl+c.
    assert_eq!(verdict("press ctrl+c", &[]), V::Allow);
    assert_eq!(verdict("hold shift", &[]), V::Allow);
}
