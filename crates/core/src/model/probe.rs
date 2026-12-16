//! Questions about a model server before it is used: does this model answer
//! and see images, and which models does the server have. For the settings
//! screens; the answers are data, and each front end puts them in its words.

use std::sync::Arc;

use serde_json::Value;

use super::config::{ModelConfig, Secret, Url};
use super::openai_compatible::{Failure, OpenAiCompatible};
use super::redact::redact;
use super::{Http, Message, Request};

/// A small red square: a model that sees it names the colour.
const RED_SQUARE: &[u8] = include_bytes!("probe-red.jpg");
const QUESTION: &str = "What is the main colour of this picture? Answer with one word.";
/// Room for a model that thinks before it answers.
const MAX_TOKENS: u32 = 800;
const MAX_REPLY: usize = 2000;
const MAX_LIST: usize = 4 * 1024 * 1024;
const MAX_MODELS: usize = 5000;

/// What went wrong, as far as it can be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// 401 or 403: the key is wrong, missing or has no access.
    BadKey,
    /// The server does not know the model.
    NoModel,
    /// The model takes no images.
    NoVision,
    /// The server answers, but not as an OpenAI-compatible API at this address.
    WrongAddress,
    /// Out of credit or too many requests.
    Quota,
    /// 5xx: the server's own trouble.
    ServerError(u16),
    /// No answer at all.
    Unreachable(Network),
    /// It answered with nothing.
    EmptyReply,
    /// Anything else: the status, when there was one, and the server's words,
    /// scrubbed of the key.
    Other(Option<u16>, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    NameNotFound,
    CannotConnect,
    Timeout,
    Certificate,
    Broken,
    Other,
}

/// How a model did on the test question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// It answered; `saw_image`: it named the colour.
    Works {
        saw_image: bool,
    },
    Failed(Problem),
}

/// Ask the model one question about a small picture.
pub fn check(config: ModelConfig, http: Arc<dyn Http>) -> Check {
    let provider = OpenAiCompatible::new(config, http);
    let request = Request {
        messages: vec![Message {
            role: "user",
            content: QUESTION.into(),
        }],
        images: vec![RED_SQUARE.to_vec()],
        max_tokens: MAX_TOKENS,
    };
    let mut reply = String::new();
    let sent = provider.send(&request, &mut |text| {
        reply.push_str(text);
        reply.len() < MAX_REPLY
    });
    match sent {
        Ok(()) if reply.trim().is_empty() => Check::Failed(Problem::EmptyReply),
        Ok(()) => Check::Works {
            saw_image: names_red(&reply),
        },
        Err(Failure::Network { why, .. }) => Check::Failed(Problem::Unreachable(network(&why))),
        Err(Failure::Refused { status, why, .. }) => Check::Failed(classify(Some(status), &why)),
        Err(Failure::Stream { why, .. }) => Check::Failed(classify(None, &why)),
    }
}

fn names_red(reply: &str) -> bool {
    let reply = reply.to_lowercase();
    ["red", "红", "rouge", "rot", "rojo", "rosso", "crimson", "scarlet"]
        .iter()
        .any(|w| reply.contains(w))
}

/// The models the server offers (`GET /models`), sorted.
pub fn list(url: &Url, key: &Secret, http: &dyn Http) -> Result<Vec<String>, Problem> {
    let mut headers = vec![("accept", "application/json".to_string())];
    if !key.expose().is_empty() {
        headers.push(("authorization", format!("Bearer {}", key.expose())));
    }
    let mut body = Vec::new();
    let status = http
        .get(&url.join("/models"), &headers, &mut |_, data| {
            body.extend_from_slice(data);
            body.len() < MAX_LIST
        })
        .map_err(|e| Problem::Unreachable(network(&e)))?;
    let scrub = |text: &str| -> String {
        let text = redact(text, &[key.expose()]);
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect()
    };
    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(&body);
        let why = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                let e = v.get("error").unwrap_or(&v);
                e.get("message")
                    .and_then(Value::as_str)
                    .or(e.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        return Err(classify(Some(status), &scrub(&why)));
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| Problem::WrongAddress)?;
    let items = value
        .get("data")
        .or_else(|| value.get("models"))
        .unwrap_or(&value)
        .as_array()
        .ok_or(Problem::WrongAddress)?;
    let mut names: Vec<String> = items
        .iter()
        .filter_map(|m| {
            let name = m
                .as_str()
                .or_else(|| ["id", "name", "model"].iter().find_map(|k| m[*k].as_str()))?;
            let name = name.trim();
            (!name.is_empty() && name.len() <= 200 && !name.contains(char::is_control)).then(|| name.to_string())
        })
        .take(MAX_MODELS)
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    Ok(names)
}

/// WinHTTP's words, see `win::http::explain`.
fn network(why: &str) -> Network {
    let why = why.to_lowercase();
    if why.contains("name was not found") {
        Network::NameNotFound
    } else if why.contains("could not connect") {
        Network::CannotConnect
    } else if why.contains("in time") {
        Network::Timeout
    } else if why.contains("certificate") {
        Network::Certificate
    } else if why.contains("broke") {
        Network::Broken
    } else {
        Network::Other
    }
}

/// Why a server said no, from its status and its words.
pub fn classify(status: Option<u16>, why: &str) -> Problem {
    let text = why.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let about_images = has(&[
        "image",
        "vision",
        "multimodal",
        "multi-modal",
        "visual",
        "unknown variant",
        "content type",
    ]);
    let unknown_model = text.contains("model")
        && has(&[
            "not found",
            "does not exist",
            "not exist",
            "invalid model",
            "unknown model",
            "no such",
            "not a valid model",
            "is not available",
        ]);
    match status {
        Some(401 | 403) => Problem::BadKey,
        Some(402) => Problem::Quota,
        Some(429) => Problem::Quota,
        Some(300..=399) => Problem::WrongAddress,
        Some(404) if text.contains("model") => Problem::NoModel,
        Some(404 | 405) => Problem::WrongAddress,
        Some(500..=599) if !about_images && !unknown_model => Problem::ServerError(status.unwrap_or(500)),
        _ if about_images => Problem::NoVision,
        _ if unknown_model => Problem::NoModel,
        _ if has(&["api key", "api_key", "apikey", "unauthorized", "authentication"]) => Problem::BadKey,
        _ if has(&["quota", "insufficient", "balance", "credit", "rate limit"]) => Problem::Quota,
        _ => Problem::Other(status, why.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::config::{Config, Role};

    struct Canned {
        status: u16,
        body: &'static str,
        sent: Mutex<Vec<String>>,
    }

    impl Http for Canned {
        fn post(
            &self,
            url: &Url,
            headers: &[(&str, String)],
            _body: &[u8],
            on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
        ) -> Result<u16, String> {
            self.get(url, headers, on_data)
        }

        fn get(
            &self,
            url: &Url,
            headers: &[(&str, String)],
            on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
        ) -> Result<u16, String> {
            let headers: Vec<String> = headers.iter().map(|(k, v)| format!("{k}={v}")).collect();
            self.sent
                .lock()
                .unwrap()
                .push(format!("{}{} {}", url.host, url.path, headers.join(" ")));
            on_data(self.status, self.body.as_bytes());
            Ok(self.status)
        }
    }

    fn canned(status: u16, body: &'static str) -> Arc<Canned> {
        Arc::new(Canned {
            status,
            body,
            sent: Mutex::new(Vec::new()),
        })
    }

    fn config() -> ModelConfig {
        let env = [
            ("BASE_URL", "https://api.example.com/v1"),
            ("MODEL", "m"),
            ("API_KEY", "sk-checkkey123456"),
        ]
        .map(|(k, v)| (format!("MOMODIVE_PLANNER_{k}"), v.to_string()));
        Config::parse("", env).unwrap().model(Role::Planner).unwrap().unwrap()
    }

    #[test]
    fn the_check_tells_what_went_wrong() {
        let ok = "data: {\"choices\":[{\"delta\":{\"content\":\"Red.\"}}]}\n\ndata: [DONE]\n\n";
        assert_eq!(check(config(), canned(200, ok)), Check::Works { saw_image: true });
        let blind = "data: {\"choices\":[{\"delta\":{\"content\":\"Blue\"}}]}\n\ndata: [DONE]\n\n";
        assert_eq!(check(config(), canned(200, blind)), Check::Works { saw_image: false });
        assert_eq!(check(config(), canned(200, "")), Check::Failed(Problem::EmptyReply));
        let cases = [
            (
                401,
                r#"{"error":{"message":"Incorrect API key provided"}}"#,
                Problem::BadKey,
            ),
            (
                404,
                r#"{"error":{"message":"The model `m` does not exist"}}"#,
                Problem::NoModel,
            ),
            (404, "<html>Not Found</html>", Problem::WrongAddress),
            (
                400,
                r#"{"error":{"message":"This model does not support image input"}}"#,
                Problem::NoVision,
            ),
            (
                400,
                r#"{"error":{"message":"Failed to deserialize: unknown variant `image_url`, expected `text`"}}"#,
                Problem::NoVision,
            ),
            (429, r#"{"error":{"message":"slow down"}}"#, Problem::Quota),
            (503, "busy", Problem::ServerError(503)),
        ];
        for (status, body, want) in cases {
            assert_eq!(
                check(config(), canned(status, body)),
                Check::Failed(want),
                "{status} {body}"
            );
        }
    }

    #[test]
    fn the_list_comes_sorted_and_the_key_only_in_its_header() {
        let http = canned(
            200,
            r#"{"object":"list","data":[{"id":"b-model"},{"id":"A-model"},{"id":"b-model"}]}"#,
        );
        let url = Url::parse("https://api.example.com/v1/").unwrap();
        let key = Secret::new("sk-listkey123456");
        assert_eq!(list(&url, &key, &*http).unwrap(), ["A-model", "b-model"]);
        let sent = http.sent.lock().unwrap().remove(0);
        assert_eq!(
            sent,
            "api.example.com/v1/models accept=application/json authorization=Bearer sk-listkey123456"
        );
        let http = canned(401, r#"{"error":{"message":"bad key sk-listkey123456"}}"#);
        assert_eq!(list(&url, &key, &*http).unwrap_err(), Problem::BadKey);
        let http = canned(500, r#"{"error":{"message":"oops, key sk-listkey123456 broke"}}"#);
        assert_eq!(list(&url, &key, &*http).unwrap_err(), Problem::ServerError(500));
        let http = canned(418, r#"{"error":{"message":"teapot sk-listkey123456"}}"#);
        match list(&url, &key, &*http).unwrap_err() {
            Problem::Other(Some(418), why) => assert!(!why.contains("listkey"), "{why}"),
            other => panic!("{other:?}"),
        }
        let http = canned(200, "<html>hello</html>");
        assert_eq!(list(&url, &key, &*http).unwrap_err(), Problem::WrongAddress);
    }
}
