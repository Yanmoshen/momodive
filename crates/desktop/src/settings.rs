//! The settings file, as the desktop app edits it.
//!
//! The file is read as plain JSON, so that saving changes only what the
//! screen changed: the model fields of `models.planner` and `models.decider`,
//! or `real_input`. Every other field stays as it was. A new file is written
//! next to the old one and then put in its place, so a crash never leaves a
//! half-written file.
//!
//! Keys go into the file and nowhere else: what the screen gets back says
//! only whether a key is saved. A key is never sent to another server than
//! the one it was saved for: a changed address needs the key again.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use momodive_core::model::config::{self, Config, Location, Role, Secret, Source, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The model fields this screen owns. Everything else in a role is kept.
const ADDRESS: &str = "base_url";
const MODEL: &str = "model";
const KEY: &str = "api_key";
const KEY_ENV: &str = "api_key_env";
const COORDINATES: &str = "coordinates";
const SAME: &str = "same_as_planner";

/// The settings file, read for editing.
pub struct Doc {
    pub path: PathBuf,
    pub portable: bool,
    root: Map<String, Value>,
}

impl Doc {
    pub fn locate() -> Result<Location, String> {
        Config::locate().ok_or_else(|| "找不到保存设置的位置：这台电脑的用户文件夹不可用。".to_string())
    }

    /// The file at its usual place.
    pub fn open() -> Result<Doc, String> {
        let location = Doc::locate()?;
        Doc::read(&location.path, location.from == Source::Portable)
    }

    pub fn read(path: &Path, portable: bool) -> Result<Doc, String> {
        let text = config::read_settings(path).map_err(|_| {
            format!(
                "设置文件打不开：{}。请检查这个文件是否被别的程序占用，或是否有权限读取。",
                path.display()
            )
        })?;
        let text = text.trim_start_matches('\u{feff}').trim();
        let root = if text.is_empty() {
            Map::new()
        } else {
            match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(root)) => root,
                _ => {
                    return Err(format!(
                        "设置文件的内容坏了，无法安全修改：{}。请用记事本打开修正，或删除它后重新设置。",
                        path.display()
                    ));
                }
            }
        };
        Ok(Doc {
            path: path.to_path_buf(),
            portable,
            root,
        })
    }

    pub fn text(&self) -> String {
        serde_json::to_string_pretty(&self.root).unwrap_or_else(|_| "{}".into()) + "\n"
    }

    /// The settings as momodive reads them, environment variables included.
    pub fn config(&self) -> Option<Config> {
        Config::parse(&self.text(), env()).ok()
    }

    /// Why momodive cannot use this file, if it cannot.
    pub fn problem(&self) -> Option<String> {
        Config::parse(&self.text(), env()).err().map(|_| {
            "设置文件里有本程序不认识的内容，运行任务时会出错。请用记事本打开检查，或删除它后重新设置。".to_string()
        })
    }

    fn role(&self, role: Role) -> Option<&Map<String, Value>> {
        self.root.get("models")?.get(role.name())?.as_object()
    }

    fn role_mut(&mut self, role: Role) -> &mut Map<String, Value> {
        let models = object(self.root.entry("models"));
        object(models.entry(role.name()))
    }

    fn text_field(&self, role: Role, name: &str) -> String {
        self.role(role)
            .and_then(|r| r.get(name))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    pub fn real_input(&self) -> bool {
        self.root.get("real_input").and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn set_real_input(&mut self, on: bool) {
        self.root.insert("real_input".into(), Value::Bool(on));
    }

    /// Write the file: a new one beside it, then in its place.
    pub fn save(&self) -> Result<(), String> {
        write_atomic(&self.path, self.text().as_bytes()).map_err(|_| {
            format!(
                "设置没能保存到 {}。请检查这个文件夹是否可写、文件是否被别的程序占用，然后再试一次。",
                self.path.display()
            )
        })
    }
}

/// The object at `entry`, made one if it is anything else.
fn object(entry: serde_json::map::Entry<'_>) -> &mut Map<String, Value> {
    let value = entry.or_insert_with(|| Value::Object(Map::new()));
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut().expect("just made an object")
}

fn env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.json");
    let temp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    // Another program reading the file at that moment can make the swap fail
    // for a moment.
    let mut tries = 0;
    loop {
        match std::fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(_) if tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&temp);
                return Err(e);
            }
        }
    }
}

/// One role on the screen. The key is never in it.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct RoleView {
    pub base_url: String,
    pub model: String,
    /// `saved`, `env` (named by api_key_env) or `none`.
    pub key: &'static str,
    pub coordinates: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelsView {
    pub planner: RoleView,
    /// `same`, `own` or `none`.
    pub decider_mode: &'static str,
    pub decider: RoleView,
    /// Environment variables set for the models, which win over the file.
    pub env_note: Option<String>,
    pub problem: Option<String>,
    pub path: String,
    pub portable: bool,
}

/// What the screen sends for one role. An empty key keeps the saved one.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RoleForm {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub coordinates: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelsForm {
    pub planner: RoleForm,
    pub decider_mode: String,
    #[serde(default)]
    pub decider: RoleForm,
}

impl Doc {
    pub fn role_view(&self, role: Role) -> RoleView {
        let key = if !self.text_field(role, KEY_ENV).is_empty() {
            "env"
        } else if !self.text_field(role, KEY).is_empty() {
            "saved"
        } else {
            "none"
        };
        let coordinates = match self.text_field(role, COORDINATES).as_str() {
            "pixels" => "pixels",
            "norm1000" => "norm1000",
            _ => "auto",
        };
        RoleView {
            base_url: self.text_field(role, ADDRESS),
            model: self.text_field(role, MODEL),
            key,
            coordinates: coordinates.into(),
        }
    }

    pub fn decider_mode(&self) -> &'static str {
        let same = self
            .role(Role::Decider)
            .and_then(|r| r.get(SAME))
            .and_then(Value::as_bool);
        if same == Some(true) {
            "same"
        } else if self.text_field(Role::Decider, ADDRESS).is_empty() && self.text_field(Role::Decider, MODEL).is_empty()
        {
            "none"
        } else {
            "own"
        }
    }

    pub fn models_view(&self) -> ModelsView {
        let set: Vec<&str> = [Role::Planner, Role::Decider]
            .into_iter()
            .filter(|role| {
                ["BASE_URL", "MODEL", "API_KEY"].iter().any(|v| {
                    let name = format!("MOMODIVE_{}_{v}", role.name().to_uppercase());
                    std::env::var(name).is_ok_and(|v| !v.trim().is_empty())
                })
            })
            .map(|role| match role {
                Role::Planner => "规划模型",
                Role::Decider => "决策模型",
            })
            .collect();
        let env_note = (!set.is_empty()).then(|| {
            format!(
                "这台电脑的环境变量里也设置了{}，运行任务时会优先使用环境变量里的值。",
                set.join("和")
            )
        });
        ModelsView {
            planner: self.role_view(Role::Planner),
            decider_mode: self.decider_mode(),
            decider: self.role_view(Role::Decider),
            env_note,
            problem: self.problem(),
            path: self.path.display().to_string(),
            portable: self.portable,
        }
    }
}

/// A checked address, with the words for what is wrong with it.
pub fn address(text: &str, what: &str) -> Result<Url, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("请填写{what}的服务地址。"));
    }
    let url = Url::parse(text).map_err(|why| {
        if why.contains("user name") {
            format!("{what}的服务地址里不能带用户名或密码，密钥请填在“密钥”一栏。")
        } else {
            format!("{what}的服务地址格式不对。它应以 https:// 开头，例如 https://api.example.com/v1")
        }
    })?;
    let cleartext = std::env::var("MOMODIVE_ALLOW_CLEARTEXT_BASE_URL").is_ok_and(|v| v == "1");
    if !url.secure && !url.loopback() && !cleartext {
        return Err(format!(
            "{what}的服务地址用的是 http://，密钥和截图会不加密地经过网络。请改用 https://（只有本机上的服务可以用 http://）。"
        ));
    }
    Ok(url)
}

fn same_server(a: &Url, b: &Url) -> bool {
    a.same_server(b)
}

const NEW_KEY: &str = "服务地址换了。为了不把密钥发到别的地方，请重新填写这个服务的密钥。";

fn check_key(key: &str, what: &str) -> Result<(), String> {
    if key.contains(|c: char| c.is_control() || c.is_whitespace() || !c.is_ascii()) {
        return Err(format!(
            "{what}的密钥里有不该有的字符（例如中文、空格或换行）。请从服务商那里重新复制一次。"
        ));
    }
    Ok(())
}

/// The model and key to test or list with, from what the screen shows. A
/// saved key goes only to the server it was saved for.
pub fn trial(doc: &Doc, role: Role, form: &RoleForm) -> Result<(Url, Secret), String> {
    let what = role_words(role);
    let url = address(&form.base_url, what)?;
    let typed = form.api_key.trim();
    if !typed.is_empty() {
        check_key(typed, what)?;
        return Ok((url, Secret::new(typed)));
    }
    let mut candidates = vec![doc.saved_server(role)];
    if role == Role::Decider {
        candidates.push(doc.saved_server(Role::Planner));
    }
    if let Some((_, key)) = candidates.into_iter().flatten().find(|(u, _)| same_server(u, &url)) {
        return Ok((url, key));
    }
    // A key the old address had is not for the new one.
    let had_key = doc.role_view(role).key != "none"
        || (role == Role::Decider && doc.decider_mode() == "same" && doc.role_view(Role::Planner).key != "none");
    if had_key && !url.loopback() {
        return Err(NEW_KEY.into());
    }
    Ok((url, Secret::default()))
}

impl Doc {
    /// The server a role's saved key is for, and that key, as momodive would
    /// use them: environment variables first.
    fn saved_server(&self, role: Role) -> Option<(Url, Secret)> {
        let same = self.role(role).and_then(|r| r.get(SAME)).and_then(Value::as_bool) == Some(true);
        if role == Role::Decider && same {
            return self.saved_server(Role::Planner);
        }
        let var = |v: &str| {
            std::env::var(format!("MOMODIVE_{}_{v}", role.name().to_uppercase()))
                .ok()
                .filter(|v| !v.trim().is_empty())
        };
        let own = self.text_field(role, ADDRESS);
        let url = Url::parse(&var("BASE_URL").unwrap_or_else(|| own.clone())).ok()?;
        // A key in the file is for the file's server only, as momodive has it.
        let moved = Url::parse(&own).map_or(true, |own| !own.same_server(&url));
        let key = var("API_KEY").unwrap_or_else(|| {
            if moved {
                return String::new();
            }
            let from = self.text_field(role, KEY_ENV);
            if from.is_empty() {
                self.text_field(role, KEY)
            } else {
                std::env::var(from).unwrap_or_default()
            }
        });
        Some((url, Secret::new(key.trim())))
    }
}

fn role_words(role: Role) -> &'static str {
    match role {
        Role::Planner => "规划模型",
        Role::Decider => "决策模型",
    }
}

impl Doc {
    /// Put the screen's models into the file. Only the model fields change.
    pub fn set_models(&mut self, form: &ModelsForm) -> Result<(), String> {
        let before = Doc {
            path: self.path.clone(),
            portable: self.portable,
            root: self.root.clone(),
        };
        self.set_role(&before, Role::Planner, &form.planner)?;
        match form.decider_mode.as_str() {
            "same" => {
                self.role_mut(Role::Decider).insert(SAME.into(), Value::Bool(true));
            }
            "own" => {
                self.role_mut(Role::Decider).remove(SAME);
                self.set_role(&before, Role::Decider, &form.decider)?;
            }
            "none" => {
                let decider = self.role_mut(Role::Decider);
                for name in [ADDRESS, MODEL, KEY, KEY_ENV, SAME] {
                    decider.remove(name);
                }
            }
            _ => return Err("请选择是否使用决策模型。".into()),
        }
        Ok(())
    }

    fn set_role(&mut self, before: &Doc, role: Role, form: &RoleForm) -> Result<(), String> {
        let what = role_words(role);
        let url = address(&form.base_url, what)?;
        let model = form.model.trim();
        if model.is_empty() {
            return Err(format!("请填写{what}的模型名，或点“读取模型列表”选一个。"));
        }
        if model.contains(char::is_control) {
            return Err(format!("{what}的模型名里有不该有的字符。"));
        }
        let coordinates = match form.coordinates.trim() {
            "" | "auto" => None,
            c @ ("pixels" | "norm1000") => Some(c),
            _ => return Err("坐标方式只能是自动、按像素或按千分比例。".into()),
        };
        let typed = form.api_key.trim();
        check_key(typed, what)?;
        // Which saved key fields go with the new address, if any.
        let old = |doc: &Doc, r: Role| {
            let address = doc.text_field(r, ADDRESS);
            let fields = doc.role(r).map(|m| (m.get(KEY).cloned(), m.get(KEY_ENV).cloned()));
            (Url::parse(&address).ok(), fields.unwrap_or_default())
        };
        let own = old(before, role);
        let mut key_fields = None;
        if typed.is_empty() {
            let mut candidates = vec![own.clone()];
            if role == Role::Decider {
                // The planner as just set: its key may be new.
                candidates.push(old(self, Role::Planner));
            }
            key_fields = candidates
                .into_iter()
                .find(|(u, _)| u.as_ref().is_some_and(|u| same_server(u, &url)))
                .map(|(_, fields)| fields);
            if key_fields.is_none() {
                let had_key =
                    matches!(&own.1, (Some(k), _) | (_, Some(k)) if k.as_str().is_some_and(|k| !k.trim().is_empty()));
                if had_key && !url.loopback() {
                    return Err(format!("{what}：{NEW_KEY}"));
                }
                key_fields = Some((None, None));
            }
        }
        let fields = self.role_mut(role);
        fields.insert(ADDRESS.into(), Value::String(form.base_url.trim().into()));
        fields.insert(MODEL.into(), Value::String(model.into()));
        match coordinates {
            Some(c) => fields.insert(COORDINATES.into(), Value::String(c.into())),
            None => fields.remove(COORDINATES),
        };
        match key_fields {
            // A typed key wins over a variable named before.
            None => {
                fields.insert(KEY.into(), Value::String(typed.into()));
                fields.remove(KEY_ENV);
            }
            Some((key, key_env)) => {
                for (name, value) in [(KEY, key), (KEY_ENV, key_env)] {
                    match value {
                        Some(v) => fields.insert(name.into(), v),
                        None => fields.remove(name),
                    };
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("momodive-desktop-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.json")
    }

    fn form(url: &str, model: &str, key: &str) -> RoleForm {
        RoleForm {
            base_url: url.into(),
            model: model.into(),
            api_key: key.into(),
            coordinates: "auto".into(),
        }
    }

    fn models(planner: RoleForm, mode: &str, decider: RoleForm) -> ModelsForm {
        ModelsForm {
            planner,
            decider_mode: mode.into(),
            decider,
        }
    }

    const BEFORE: &str = r#"{
        "models": {"planner": {"base_url": "https://a.example/v1", "model": "old", "api_key": "sk-first-key-0001",
                               "max_tokens": 900, "extra_body": {"x": 1}}},
        "real_input": false, "max_turns": 9, "someone_elses": {"keep": [1, 2]}
    }"#;

    #[test]
    fn saving_keeps_every_other_field_and_replaces_the_file_whole() {
        let path = scratch("keep");
        std::fs::write(&path, BEFORE).unwrap();
        let mut doc = Doc::read(&path, false).unwrap();
        let new = models(form("https://a.example/v1/", "new", ""), "same", RoleForm::default());
        doc.set_models(&new).unwrap();
        doc.save().unwrap();
        let mut doc = Doc::read(&path, false).unwrap();
        doc.set_real_input(true);
        doc.save().unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let p = &saved["models"]["planner"];
        assert_eq!(
            (&p["model"], &p["api_key"]),
            (&"new".into(), &"sk-first-key-0001".into())
        );
        assert_eq!((&p["max_tokens"], &p["extra_body"]["x"]), (&900.into(), &1.into()));
        assert_eq!(saved["models"]["decider"]["same_as_planner"], true);
        assert_eq!((&saved["max_turns"], &saved["real_input"]), (&9.into(), &true.into()));
        assert_eq!(saved["someone_elses"]["keep"][1], 2);
        // No temporary file is left behind.
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1);
        // momodive reads what was written.
        let c = Config::parse(&std::fs::read_to_string(&path).unwrap(), []);
        assert!(c.is_err(), "the unknown field stays, and momodive still refuses it");
    }

    #[test]
    fn a_new_place_and_a_broken_file() {
        let path = scratch("new").with_file_name("sub").join("config.json");
        let mut doc = Doc::read(&path, true).unwrap();
        assert_eq!(doc.models_view().decider_mode, "none");
        doc.set_models(&models(
            form("http://localhost:11434/v1", "qwen3-vl", ""),
            "none",
            RoleForm::default(),
        ))
        .unwrap();
        doc.save().unwrap();
        let c = Config::parse(&std::fs::read_to_string(&path).unwrap(), []).unwrap();
        assert_eq!(c.model(Role::Planner).unwrap().unwrap().model, "qwen3-vl");
        assert!(c.model(Role::Decider).unwrap().is_none());
        std::fs::write(&path, "{ not json").unwrap();
        let e = Doc::read(&path, true).err().unwrap();
        assert!(e.contains("坏了"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn a_key_stays_with_its_server() {
        let path = scratch("key");
        std::fs::write(&path, BEFORE).unwrap();
        let doc = Doc::read(&path, false).unwrap();
        // Same server: the saved key is used, also for a decider that asks.
        let (_, key) = trial(&doc, Role::Planner, &form("https://a.example/v2", "m", "")).unwrap();
        assert_eq!(key.expose(), "sk-first-key-0001");
        let (_, key) = trial(&doc, Role::Decider, &form("https://A.example/v1", "m", "")).unwrap();
        assert_eq!(key.expose(), "sk-first-key-0001");
        // Another server: not without a key typed anew.
        let e = trial(&doc, Role::Planner, &form("https://b.example/v1", "m", "")).unwrap_err();
        assert!(e.contains("重新填写"), "{e}");
        assert!(trial(&doc, Role::Planner, &form("https://a.example:8443/v1", "m", "")).is_err());
        let (_, key) = trial(
            &doc,
            Role::Planner,
            &form("https://b.example/v1", "m", "sk-other-key-02"),
        )
        .unwrap();
        assert_eq!(key.expose(), "sk-other-key-02");
        // This computer's own server needs none, and gets none.
        let (_, key) = trial(&doc, Role::Planner, &form("http://127.0.0.1:1234/v1", "m", "")).unwrap();
        assert_eq!(key.expose(), "");

        let mut doc = Doc::read(&path, false).unwrap();
        let moved = models(form("https://b.example/v1", "m", ""), "none", RoleForm::default());
        assert!(doc.set_models(&moved).unwrap_err().contains("重新填写"));
        let local = models(form("http://localhost:8000/v1", "m", ""), "none", RoleForm::default());
        doc.set_models(&local).unwrap();
        assert!(!doc.text().contains("sk-first-key"), "the old server's key is gone");
        let mut doc = Doc::read(&path, false).unwrap();
        let own = models(
            form("https://a.example/v1", "m", ""),
            "own",
            form("https://a.example/v1", "judge", ""),
        );
        doc.set_models(&own).unwrap();
        assert_eq!(doc.text().matches("sk-first-key-0001").count(), 2);
        assert_eq!(doc.decider_mode(), "own");
        assert!(
            doc.set_models(&models(
                form("https://a.example/v1", "m", "bad key\n"),
                "none",
                RoleForm::default()
            ))
            .is_err()
        );
        assert!(
            doc.set_models(&models(
                form("http://10.1.2.3/v1", "m", "k"),
                "none",
                RoleForm::default()
            ))
            .is_err()
        );
    }

    #[test]
    fn the_screen_never_gets_a_key() {
        let path = scratch("view");
        std::fs::write(&path, BEFORE).unwrap();
        let doc = Doc::read(&path, false).unwrap();
        let view = serde_json::to_string(&doc.models_view()).unwrap();
        assert!(!view.contains("sk-first"), "{view}");
        assert!(view.contains(r#""key":"saved""#), "{view}");
        // Nor any error about it.
        for e in [
            doc.clone_with(r#"{"models": {"planner": {"api_key": 5}}}"#)
                .problem()
                .unwrap_or_default(),
            trial(&doc, Role::Planner, &form("https://b.example/v1", "m", "")).unwrap_err(),
            Doc::read(&path.with_file_name("x"), false)
                .map(|_| String::new())
                .unwrap_or_else(|e| e),
        ] {
            assert!(!e.contains("sk-first"), "{e}");
        }
    }

    impl Doc {
        fn clone_with(&self, text: &str) -> Doc {
            Doc {
                path: self.path.clone(),
                portable: false,
                root: serde_json::from_str(text).unwrap(),
            }
        }
    }
}
