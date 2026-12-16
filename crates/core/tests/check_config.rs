//! The settings file and the model addresses: odd files, keys that must not
//! show, and addresses that would send a key unencrypted.

use std::sync::{Mutex, MutexGuard};

use momodive_core::model::config::{Config, Role, Secret, Url};

const KEY: &str = "sk-check-config-0123456789";

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn planner(file: &str) -> String {
    format!("{{\"models\": {{\"planner\": {{\"base_url\": \"https://a.example/v1\", \"model\": \"m\", {file}}}}}}}")
}

#[test]
fn empty_blank_and_byte_order_marked_files_are_fine() {
    for text in [
        "",
        "   \r\n",
        "\u{feff}",
        "\u{feff}{}",
        "{}",
        "\u{feff}{\"real_input\": true}\r\n",
    ] {
        let c = Config::parse(text, []).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert!(c.model(Role::Planner).unwrap().is_none(), "{text:?}");
    }
    assert!(
        Config::parse("\u{feff}{\"real_input\": true}", [])
            .unwrap()
            .real_input()
    );
}

#[test]
fn broken_files_say_where_without_quoting_a_value() {
    for text in [
        format!("{{\"models\": {{\"planner\": {{\"api_key\": \"{KEY}\""),
        format!("{{\"real_input\": \"{KEY}\"}}"),
        format!("{{\"{KEY}\": 1}}"),
        format!("{{\"models\": {{\"planner\": {{\"{KEY}\": 1}}}}}}"),
        format!("{{\"max_turns\": -1, \"x\": \"{KEY}\"}}"),
        format!("[\"{KEY}\"]"),
        "{\"real_input\": true,}".to_string(),
    ] {
        let e = Config::parse(&text, []).unwrap_err();
        assert!(e.contains("line") && e.contains("column"), "{e}");
        assert!(!e.contains(KEY) && !e.contains("check-config"), "{e}");
    }
}

#[test]
fn unknown_names_are_refused() {
    // The file has to be the one momodive understands; a typo is no silent default.
    assert!(Config::parse("{\"real_imput\": true}", []).is_err());
    assert!(Config::parse(&planner("\"api_kye\": \"x\""), []).is_err());
}

#[test]
fn a_key_never_shows_in_debug_output_or_errors() {
    let c = Config::parse(&planner(&format!("\"api_key\": \"{KEY}\"")), []).unwrap();
    let m = c.model(Role::Planner).unwrap().unwrap();
    assert_eq!(m.key.expose(), KEY);
    let shown = format!("{c:?} {m:?} {:?}", m.key);
    assert!(!shown.contains(KEY), "{shown}");
    assert_eq!(format!("{:?}", Secret::new("")), "none");
    // A key from the environment, in the model's own settings.
    let c = Config::parse(&planner("\"api_key_env\": \"MY_KEY\""), env(&[("MY_KEY", KEY)])).unwrap();
    let m = c.model(Role::Planner).unwrap().unwrap();
    assert_eq!(m.key.expose(), KEY);
    assert!(!format!("{m:?}").contains(KEY));
    // A key with a line break, which would split the header, is refused unseen.
    let bad = format!("{KEY}\\r\\nX-Evil: 1");
    let e = Config::parse(&planner(&format!("\"api_key\": \"{bad}\"")), [])
        .unwrap()
        .model(Role::Planner)
        .unwrap_err();
    assert!(!e.contains(KEY), "{e}");
    // A key put into api_key_env by mistake is not repeated.
    let e = Config::parse(&planner(&format!("\"api_key_env\": \"{KEY}\"")), [])
        .unwrap()
        .model(Role::Planner)
        .unwrap_err();
    assert!(!e.contains(KEY), "{e}");
}

#[test]
fn a_key_from_the_environment_never_shows_in_the_settings_debug_output() {
    for pairs in [
        [("MOMODIVE_PLANNER_API_KEY", KEY), ("UNRELATED", "x")],
        [("MY_KEY", KEY), ("UNRELATED", "x")],
    ] {
        let c = Config::parse(&planner("\"api_key_env\": \"MY_KEY\""), env(&pairs)).unwrap();
        let shown = format!("{c:?}");
        assert!(!shown.contains(KEY), "{shown}");
    }
}

#[test]
fn cleartext_goes_to_this_computer_only() {
    let check = |url: &str, allow: bool| {
        let mut e = env(&[("MOMODIVE_PLANNER_BASE_URL", url), ("MOMODIVE_PLANNER_MODEL", "m")]);
        if allow {
            e.push(("MOMODIVE_ALLOW_CLEARTEXT_BASE_URL".into(), "1".into()));
        }
        Config::parse("", e).unwrap().model(Role::Planner)
    };
    for local in [
        "http://localhost:11434/v1",
        "http://LOCALHOST/v1",
        "http://localhost./v1",
        "http://127.0.0.1:8000/v1",
        "http://127.8.9.10/v1",
        "http://[::1]:8000/v1",
    ] {
        assert!(check(local, false).is_ok(), "{local}");
    }
    for remote in [
        "http://10.0.0.5/v1",
        "http://192.168.1.2:11434/v1",
        "http://localhost.example.com/v1",
        "http://127.0.0.1.nip.io/v1",
        "http://0.0.0.0/v1",
        "http://[::ffff:127.0.0.1]/v1",
        "http://example.com/v1",
        "HTTP://example.com/v1",
    ] {
        let e = check(remote, false).unwrap_err();
        assert!(e.contains("unencrypted"), "{remote}: {e}");
        assert!(check(remote, true).is_ok(), "{remote} with the override");
    }
    assert!(check("https://10.0.0.5/v1", false).is_ok());
    for refused in [
        "http://user:pw@localhost/v1",
        "http://localhost@example.com/v1",
        "https://a.example/v1?key=x",
        "https://a.example/v1#x",
        "file:///c:/x",
        "https:// a.example",
    ] {
        assert!(Url::parse(refused).is_err(), "{refused}");
        let e = check(refused, true).unwrap_err();
        assert!(!e.contains("pw@") && !e.contains("key=x"), "{e}");
    }
}

/// The tests below set the process's environment: one at a time.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("momodive-check-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn a_missing_file_is_fine_unless_it_was_named() {
    let _env = serial();
    let appdata = scratch("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    // SAFETY: the tests that touch the environment hold `serial`.
    unsafe {
        std::env::remove_var("MOMODIVE_CONFIG");
        std::env::set_var("APPDATA", &appdata);
    }
    assert_eq!(Config::path().unwrap(), appdata.join("momodive").join("config.json"));
    assert!(Config::load().is_ok(), "no file in %APPDATA%");
    // A named file that is not there yet means nothing is set: the desktop
    // app's first run, which then creates it there.
    let named = scratch("missing.json");
    unsafe { std::env::set_var("MOMODIVE_CONFIG", &named) };
    let c = Config::load().unwrap();
    assert!(c.model(Role::Planner).unwrap().is_none());
    assert!(c.model(Role::Decider).unwrap().is_none());
    unsafe { std::env::set_var("MOMODIVE_CONFIG", "") };
    assert_eq!(Config::path().unwrap(), appdata.join("momodive").join("config.json"));
}

#[test]
fn a_file_written_by_windows_powershell_loads() {
    let _env = serial();
    let path = scratch("bom.json");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"{\r\n  \"real_input\": true,\r\n  \"max_turns\": 3\r\n}\r\n");
    std::fs::write(&path, bytes).unwrap();
    unsafe {
        std::env::set_var("MOMODIVE_CONFIG", &path);
        std::env::remove_var("MOMODIVE_REAL_INPUT");
    }
    let c = Config::load().unwrap();
    assert!(c.real_input());
    assert_eq!(c.max_turns(), Some(3));
    // The environment wins over the file.
    unsafe { std::env::set_var("MOMODIVE_REAL_INPUT", "0") };
    assert!(!Config::load().unwrap().real_input());
    unsafe { std::env::remove_var("MOMODIVE_REAL_INPUT") };
}
