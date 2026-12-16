//! Settings: which model does what, and what the user allows.
//!
//! They come from `%APPDATA%\momodive\config.json` (or the file named by
//! `MOMODIVE_CONFIG`) and from environment variables, which win:
//!
//! ```json
//! {
//!   "models": {
//!     "planner": { "base_url": "https://openrouter.ai/api/v1", "model": "google/gemini-3.1-flash-lite",
//!                  "api_key_env": "OPENROUTER_API_KEY" },
//!     "decider": { "base_url": "...", "model": "...", "api_key": "..." }
//!   },
//!   "real_input": false
//! }
//! ```
//!
//! `MOMODIVE_PLANNER_BASE_URL`, `MOMODIVE_PLANNER_MODEL` and
//! `MOMODIVE_PLANNER_API_KEY` (and the same with `DECIDER`) set one value.
//!
//! The working directory is never read: a cloned repository must not choose
//! where screenshots and keys go.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::Space;

/// What a model is used for. Each role has its own server, key and model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Reads the screenshot and writes the next command lines.
    Planner,
    /// Judges from the screenshot whether the task is done. Optional.
    Decider,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Planner => "planner",
            Role::Decider => "decider",
        }
    }
}

/// A key. Printing it, also with `{:?}`, never shows it.
#[derive(Clone, Default, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }
    /// The value, for the request header and for scrubbing messages only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(if self.0.is_empty() { "none" } else { "[redacted]" })
    }
}

/// An http(s) address, taken apart and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// With the leading slash and without a trailing one; may be empty.
    pub path: String,
}

impl Url {
    /// Errors never repeat the address: it may hold a credential.
    pub fn parse(url: &str) -> Result<Url, &'static str> {
        const BAD: &str = "is not a valid http:// or https:// address";
        let url = url.trim();
        let (scheme, rest) = url.split_once("://").ok_or(BAD)?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return Err(BAD),
        };
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if host.contains('@') {
            return Err("must not hold a user name or password");
        }
        if rest.contains(['?', '#']) || rest.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(BAD);
        }
        // `[::1]:8000`: the port comes after the bracket.
        let colon = host.rfind(':').filter(|i| !host[*i..].contains(']'));
        let (host, port) = match colon {
            Some(i) => (&host[..i], host[i + 1..].parse().map_err(|_| BAD)?),
            None => (host, if secure { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err(BAD);
        }
        Ok(Url {
            secure,
            host: host.to_ascii_lowercase(),
            port,
            path: path.trim_end_matches('/').to_string(),
        })
    }

    pub fn join(&self, path: &str) -> Url {
        Url {
            path: format!("{}{path}", self.path),
            ..self.clone()
        }
    }

    pub fn loopback(&self) -> bool {
        let host = self.host.trim_matches(['[', ']']).trim_end_matches('.');
        host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    /// The host itself or a name under it.
    pub fn is_host(&self, name: &str) -> bool {
        self.host == name || self.host.strip_suffix(name).is_some_and(|rest| rest.ends_with('.'))
    }
}

/// One role's model, ready to use.
#[derive(Debug, Clone)]
pub struct ModelConfig {
    pub url: Url,
    pub model: String,
    pub key: Secret,
    /// How the model writes coordinates; `None` goes by its name.
    pub space: Option<Space>,
    pub max_tokens: u32,
    pub reasoning_effort: String,
    /// Keep an Ollama model thinking. Off: it starts with the first command.
    pub think: bool,
    /// Fields added to every request, for servers that need their own.
    pub extra_body: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ModelFile {
    base_url: String,
    model: String,
    api_key: Secret,
    api_key_env: String,
    coordinates: String,
    max_tokens: Option<u32>,
    reasoning_effort: String,
    think: bool,
    extra_body: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    models: Models,
    real_input: bool,
    max_turns: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Models {
    planner: ModelFile,
    decider: ModelFile,
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    file: File,
    env: BTreeMap<String, String>,
}

/// The environment variable for one value of a role.
fn env_name(role: Role, value: &str) -> String {
    format!("MOMODIVE_{}_{value}", role.name().to_uppercase())
}

impl Config {
    /// Where the settings file is: `MOMODIVE_CONFIG`, or the user's own.
    pub fn path() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("MOMODIVE_CONFIG").filter(|p| !p.is_empty()) {
            return Some(path.into());
        }
        Some(
            PathBuf::from(std::env::var_os("APPDATA")?)
                .join("momodive")
                .join("config.json"),
        )
    }

    /// Read the settings. No file is fine unless `MOMODIVE_CONFIG` names one.
    pub fn load() -> Result<Config, String> {
        let text = match Config::path() {
            Some(path) => match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && std::env::var_os("MOMODIVE_CONFIG").is_none() => {
                    String::new()
                }
                Err(e) => return Err(format!("the settings file cannot be read: {}", e.kind())),
            },
            None => String::new(),
        };
        Config::parse(
            &text,
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        )
    }

    pub fn parse(text: &str, env: impl IntoIterator<Item = (String, String)>) -> Result<Config, String> {
        // Windows PowerShell 5.1 writes a byte order mark.
        let text = text.trim_start_matches('\u{feff}').trim();
        let file = if text.is_empty() {
            File::default()
        } else {
            // serde's own message may quote a value, and a value may be a key.
            serde_json::from_str(text).map_err(|e| {
                let what = if e.is_data() {
                    "has an unknown name or a value of the wrong type"
                } else {
                    "is not valid JSON"
                };
                format!("the settings file {what} (line {}, column {})", e.line(), e.column())
            })?
        };
        let env = env.into_iter().filter(|(_, v)| !v.trim().is_empty()).collect();
        Ok(Config { file, env })
    }

    /// The user allowed real mouse and keyboard input.
    pub fn real_input(&self) -> bool {
        match self.env.get("MOMODIVE_REAL_INPUT") {
            Some(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
            None => self.file.real_input,
        }
    }

    /// Turns a task may take, when the user set it.
    pub fn max_turns(&self) -> Option<u32> {
        Some(self.file.max_turns).filter(|n| *n > 0)
    }

    /// The model for a role. `None`: nothing is set for it.
    pub fn model(&self, role: Role) -> Result<Option<ModelConfig>, String> {
        let file = match role {
            Role::Planner => &self.file.models.planner,
            Role::Decider => &self.file.models.decider,
        };
        let name = role.name();
        let pick = |value: &str, from_file: &str| {
            let set = self.env.get(&env_name(role, value)).map_or(from_file, String::as_str);
            set.trim().to_string()
        };
        let (base_url, model) = (pick("BASE_URL", &file.base_url), pick("MODEL", &file.model));
        if base_url.is_empty() && model.is_empty() {
            return Ok(None);
        }
        for (value, env, field) in [(&base_url, "BASE_URL", "base_url"), (&model, "MODEL", "model")] {
            if value.is_empty() {
                let env = env_name(role, env);
                return Err(format!(
                    "the {name} model has no {field} (models.{name}.{field} or {env})"
                ));
            }
        }
        let url = Url::parse(&base_url).map_err(|why| format!("the {name} model's base_url {why}"))?;
        let cleartext = self
            .env
            .get("MOMODIVE_ALLOW_CLEARTEXT_BASE_URL")
            .is_some_and(|v| v == "1");
        if !url.secure && !url.loopback() && !cleartext {
            return Err(format!(
                "the {name} model's base_url uses http:// to another computer, which would send the key and \
                 screenshots unencrypted; use https://, or set MOMODIVE_ALLOW_CLEARTEXT_BASE_URL=1"
            ));
        }
        Ok(Some(ModelConfig {
            url,
            model,
            key: self.key(role, file)?,
            space: match file.coordinates.trim() {
                "" | "auto" => None,
                "pixels" => Some(Space::Pixels),
                "norm1000" => Some(Space::Norm1000),
                _ => return Err(format!("models.{name}.coordinates has to be auto, pixels or norm1000")),
            },
            max_tokens: file.max_tokens.unwrap_or(600).max(1),
            reasoning_effort: file.reasoning_effort.trim().to_string(),
            think: file.think,
            extra_body: file.extra_body.clone(),
        }))
    }

    /// The role's own variable, then the one the file names, then the file.
    fn key(&self, role: Role, file: &ModelFile) -> Result<Secret, String> {
        let name = role.name();
        let key = if let Some(key) = self.env.get(&env_name(role, "API_KEY")) {
            key.as_str()
        } else if !file.api_key_env.trim().is_empty() {
            let from = file.api_key_env.trim();
            self.env.get(from).map(String::as_str).ok_or_else(|| {
                // A key put there by mistake must not be shown.
                let from = if from.len() <= 64
                    && from
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    format!(" {from}")
                } else {
                    String::new()
                };
                format!("the environment variable{from} named by models.{name}.api_key_env is not set")
            })?
        } else {
            file.api_key.expose()
        };
        let key = key.trim();
        if key.contains(|c: char| c.is_control() || !c.is_ascii()) {
            return Err(format!("the {name} model's key has characters a key cannot have"));
        }
        // A local server needs none.
        Ok(Secret::new(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn roles_are_separate_and_the_environment_wins() {
        let file = r#"{"models": {
            "planner": {"base_url": "https://a.example/v1/", "model": "one", "api_key": "file-key-1"},
            "decider": {"base_url": "http://localhost:8000/v1", "model": "two", "api_key_env": "MY_KEY"}
        }, "real_input": true}"#;
        let c = Config::parse(
            file,
            env(&[("MOMODIVE_PLANNER_MODEL", "three"), ("MY_KEY", "env-key-2")]),
        )
        .unwrap();
        let p = c.model(Role::Planner).unwrap().unwrap();
        assert_eq!((p.model.as_str(), p.key.expose()), ("three", "file-key-1"));
        assert_eq!(p.url.join("/chat/completions").path, "/v1/chat/completions");
        let d = c.model(Role::Decider).unwrap().unwrap();
        assert_eq!((d.model.as_str(), d.key.expose()), ("two", "env-key-2"));
        assert!(d.url.loopback() && !d.url.secure && c.real_input());
        assert!(Config::parse("", []).unwrap().model(Role::Planner).unwrap().is_none());
    }

    #[test]
    fn nothing_shows_a_key() {
        let file =
            r#"{"models": {"planner": {"base_url": "https://a.example", "model": "m", "api_key": "sk-very-secret"}}}"#;
        let c = Config::parse(file, []).unwrap();
        assert!(!format!("{c:?} {:?}", c.model(Role::Planner)).contains("very-secret"));
        let e = Config::parse(r#"{"models": "sk-very-secret"}"#, []).unwrap_err();
        assert!(e.contains("line 1") && !e.contains("secret"), "{e}");
        let file = r#"{"models": {"planner": {"base_url": "https://a.example", "model": "m", "api_key_env": "sk-very-secret"}}}"#;
        let e = Config::parse(file, []).unwrap().model(Role::Planner).unwrap_err();
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn unsafe_addresses_are_refused() {
        for bad in [
            "ftp://a/v1",
            "https://",
            "https://u:p@a/v1",
            "https://a:x/v1",
            "https://a/v1?key=1",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Url::parse("http://[::1]:8000/v1").unwrap().port, 8000);
        assert!(Url::parse("http://[::1]:8000").unwrap().loopback());
        let c = |url: &str| {
            Config::parse(
                "",
                env(&[("MOMODIVE_PLANNER_BASE_URL", url), ("MOMODIVE_PLANNER_MODEL", "m")]),
            )
            .unwrap()
            .model(Role::Planner)
        };
        assert!(c("http://10.0.0.5/v1").unwrap_err().contains("unencrypted"));
        assert!(c("https://10.0.0.5/v1").is_ok());
    }
}
