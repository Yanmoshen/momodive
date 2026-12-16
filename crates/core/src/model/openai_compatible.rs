//! OpenAI-compatible Chat Completions, streamed: OpenRouter, DeepSeek,
//! Ollama, LM Studio, vLLM, any server that speaks `/chat/completions`.
//! Follows Freefall's `providers/openai_compatible.py` and the classes that
//! extend it.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::config::ModelConfig;
use super::redact::redact;
use super::sse::Sse;
use super::{Http, Provider, Request, Space, base64};

const OLLAMA_PORT: u16 = 11434;
const MAX_ERROR_BODY: usize = 64 * 1024;

/// Servers that need fields of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Compatible,
    OpenRouter,
    DeepSeek,
    Ollama,
}

/// Why a request failed. Every text in it is scrubbed of the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No answer came: the network, the server's name, its certificate.
    Network { host: String, why: String },
    /// The server answered with an error status, and why in its own words.
    Refused { host: String, status: u16, why: String },
    /// The answer began, then reported an error.
    Stream { host: String, why: String },
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Failure::Network { host, why } => write!(f, "{host}: {why}"),
            Failure::Refused { host, status, why } => {
                let sep = if why.is_empty() { "" } else { ": " };
                write!(f, "HTTP {status} from {host}{sep}{why}")
            }
            Failure::Stream { host, why } => write!(f, "{host} error: {why}"),
        }
    }
}

pub struct OpenAiCompatible {
    http: Arc<dyn Http>,
    config: ModelConfig,
    vendor: Vendor,
}

impl OpenAiCompatible {
    pub fn new(config: ModelConfig, http: Arc<dyn Http>) -> OpenAiCompatible {
        let url = &config.url;
        let vendor = if url.is_host("openrouter.ai") {
            Vendor::OpenRouter
        } else if url.is_host("deepseek.com") {
            Vendor::DeepSeek
        } else if url.loopback() && url.port == OLLAMA_PORT {
            Vendor::Ollama
        } else {
            Vendor::Compatible
        };
        OpenAiCompatible { http, config, vendor }
    }

    fn payload(&self, request: &Request) -> Value {
        let mut messages: Vec<Value> = request
            .messages
            .iter()
            .map(|m| json!({"role": m.role, "content": m.content}))
            .collect();
        if !request.images.is_empty() {
            if request.messages.last().is_none_or(|m| m.role != "user") {
                messages.push(json!({"role": "user", "content": ""}));
            }
            let mut parts: Vec<Value> = request
                .images
                .iter()
                .map(|jpeg| {
                    let url = format!("data:image/jpeg;base64,{}", base64(jpeg));
                    json!({"type": "image_url", "image_url": {"url": url}})
                })
                .collect();
            if let Some(last) = messages.last_mut() {
                let text = last["content"].take();
                if text.as_str().is_some_and(|t| !t.is_empty()) {
                    parts.push(json!({"type": "text", "text": text}));
                }
                last["content"] = parts.into();
            }
        }
        let mut body = Map::new();
        body.insert("model".into(), json!(self.config.model));
        body.insert("messages".into(), messages.into());
        body.insert("stream".into(), json!(true));
        body.insert("max_tokens".into(), json!(request.max_tokens));
        body.insert("temperature".into(), json!(0.2));
        body.insert("stream_options".into(), json!({"include_usage": true}));
        // Thinking delays the first command and can use up max_tokens before
        // any command is written: off where the server has a switch for it.
        match self.vendor {
            Vendor::OpenRouter => {
                body.insert("reasoning".into(), json!({"enabled": false}));
            }
            Vendor::DeepSeek => {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
            // /v1 reads the first, the native API the second.
            Vendor::Ollama if !self.config.think => {
                body.insert("reasoning_effort".into(), json!("none"));
                body.insert("think".into(), json!(false));
            }
            _ if !self.config.reasoning_effort.is_empty() => {
                body.insert("reasoning_effort".into(), json!(self.config.reasoning_effort));
            }
            _ => {}
        }
        body.extend(self.config.extra_body.clone());
        body.into()
    }

    pub(crate) fn scrub(&self, text: &str, max: usize) -> String {
        // Scrubbed before it is cut, so no key is left half visible.
        let text = redact(text, &[self.config.key.expose()]);
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(max)
            .collect()
    }

    /// What the server says went wrong: its message and code, nothing else of
    /// the body.
    pub(crate) fn error_text(&self, body: &[u8]) -> String {
        let raw = String::from_utf8_lossy(body);
        let text = match serde_json::from_str::<Value>(&raw) {
            Ok(v) => {
                let v = v.get(0).unwrap_or(&v);
                let e = v.get("error").unwrap_or(v);
                let field = |names: &[&str]| {
                    names.iter().find_map(|n| match &e[*n] {
                        Value::String(s) if !s.is_empty() => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                };
                let text = field(&["message", "type", "status"])
                    .or_else(|| e.as_str().map(str::to_string))
                    .unwrap_or_else(|| e.to_string());
                match field(&["code", "status"]) {
                    Some(code) if !text.contains(&code) => format!("{text} ({code})"),
                    _ => text,
                }
            }
            Err(_) => raw.into_owned(),
        };
        self.scrub(&text, 400)
    }

    /// One event of the stream. `Ok(false)`: the caller wants no more.
    fn event(&self, ev: &Value, on_text: &mut dyn FnMut(&str) -> bool) -> Result<bool, Failure> {
        if let Some(e) = ev.get("error").filter(|e| !e.is_null()) {
            let text = e["message"].as_str().or(e.as_str()).unwrap_or("unknown error");
            return Err(Failure::Stream {
                host: self.config.url.host.clone(),
                why: self.scrub(text, 200),
            });
        }
        for choice in ev["choices"].as_array().into_iter().flatten() {
            if let Some(text) = choice["delta"]["content"].as_str().filter(|t| !t.is_empty())
                && !on_text(text)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Provider for OpenAiCompatible {
    fn name(&self) -> String {
        format!("{} at {}", self.config.model, self.config.url.host)
    }

    fn space(&self) -> Space {
        self.config.space.unwrap_or_else(|| {
            // Asked for pixels, deepseek-flash often misses vertically.
            if self.vendor == Vendor::DeepSeek {
                Space::Norm1000
            } else {
                model_space(&self.config.model)
            }
        })
    }

    fn stream(&self, request: &Request, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String> {
        self.send(request, on_text).map_err(|e| e.to_string())
    }
}

impl OpenAiCompatible {
    /// [`Provider::stream`], telling apart why it failed.
    pub fn send(&self, request: &Request, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), Failure> {
        let mut headers = vec![("content-type", "application/json".to_string())];
        if !self.config.key.expose().is_empty() {
            headers.push(("authorization", format!("Bearer {}", self.config.key.expose())));
        }
        if self.vendor == Vendor::OpenRouter {
            headers.push(("x-title", "momodive".to_string()));
        }
        let body = self.payload(request).to_string();
        let url = self.config.url.join("/chat/completions");
        let mut sse = Sse::default();
        let mut refused = Vec::new();
        let mut outcome = Ok(true);
        let status = self
            .http
            .post(&url, &headers, body.as_bytes(), &mut |status, data| {
                if !(200..300).contains(&status) {
                    refused.extend_from_slice(data);
                    return refused.len() < MAX_ERROR_BODY;
                }
                for ev in sse.feed(data) {
                    outcome = self.event(&ev, on_text);
                    if !matches!(outcome, Ok(true)) {
                        return false;
                    }
                }
                !sse.done
            })
            .map_err(|e| Failure::Network {
                host: url.host.clone(),
                why: self.scrub(&e, 300),
            })?;
        if !(200..300).contains(&status) {
            return Err(Failure::Refused {
                host: url.host.clone(),
                status,
                why: self.error_text(&refused),
            });
        }
        if outcome? {
            for ev in sse.finish() {
                if !self.event(&ev, on_text)? {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// How a model writes coordinates, by its name.
fn model_space(model: &str) -> Space {
    let model = model.to_lowercase();
    let name = model.rsplit('/').next().unwrap_or_default();
    // Qwen3-VL uses the grid; Qwen2.5-VL uses pixels.
    let qwen3_vl = name
        .strip_prefix("qwen3-vl")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '-']));
    if qwen3_vl || model.contains("gemini") {
        Space::Norm1000
    } else {
        Space::Pixels
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::Message;
    use crate::model::config::{Config, Role, Url};

    /// Answers every request with the same status and body.
    struct Canned {
        status: u16,
        body: &'static str,
        sent: Mutex<Vec<(String, Value)>>,
    }

    impl Http for Canned {
        fn post(
            &self,
            url: &Url,
            headers: &[(&str, String)],
            body: &[u8],
            on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
        ) -> Result<u16, String> {
            let headers: Vec<String> = headers.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let sent = (
                format!("{}{} {}", url.host, url.path, headers.join(" ")),
                serde_json::from_slice(body).unwrap(),
            );
            self.sent.lock().unwrap().push(sent);
            for part in self.body.as_bytes().chunks(7) {
                if !on_data(self.status, part) {
                    break;
                }
            }
            Ok(self.status)
        }
    }

    fn ask(url: &str, model: &str, status: u16, body: &'static str) -> (Result<String, String>, String, Value) {
        let http = Arc::new(Canned {
            status,
            body,
            sent: Mutex::new(Vec::new()),
        });
        let env = [("BASE_URL", url), ("MODEL", model), ("API_KEY", "topsecretkey")]
            .map(|(k, v)| (format!("MOMODIVE_PLANNER_{k}"), v.to_string()));
        let config = Config::parse("", env).unwrap().model(Role::Planner).unwrap().unwrap();
        let provider = OpenAiCompatible::new(config, http.clone());
        let request = Request {
            messages: vec![
                Message {
                    role: "system",
                    content: "S".into(),
                },
                Message {
                    role: "user",
                    content: "U".into(),
                },
            ],
            images: vec![b"foo".to_vec()],
            max_tokens: 600,
        };
        let mut text = String::new();
        let out = provider.stream(&request, &mut |t| {
            text.push_str(t);
            true
        });
        let (head, body) = http.sent.lock().unwrap().remove(0);
        (out.map(|()| text), head, body)
    }

    const REPLY: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"press #1\"}}]}\n\n\
                         data: {\"choices\":[{\"delta\":{\"content\":\"\\n\"}}]}\n\ndata: [DONE]\n\n";

    #[test]
    fn the_request_is_chat_completions_with_the_image_first() {
        let (text, head, body) = ask("https://api.example.com/v1", "m", 200, REPLY);
        assert_eq!(text.unwrap(), "press #1\n");
        assert!(head.starts_with("api.example.com/v1/chat/completions "));
        assert!(head.contains("authorization=Bearer topsecretkey"));
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts[0]["image_url"]["url"], "data:image/jpeg;base64,Zm9v");
        assert_eq!(parts[1]["text"], "U");
        assert_eq!((&body["stream"], &body["max_tokens"]), (&json!(true), &json!(600)));
        assert!(body.get("reasoning").is_none());
        let (_, _, body) = ask("https://openrouter.ai/api/v1", "m", 200, REPLY);
        assert_eq!(body["reasoning"], json!({"enabled": false}));
        let (_, _, body) = ask("http://localhost:11434/v1", "m", 200, REPLY);
        assert_eq!(body["think"], json!(false));
    }

    #[test]
    fn errors_say_why_without_the_key() {
        let body =
            r#"{"error": {"message": "Incorrect API key: topsecretkey", "code": "invalid_api_key", "org": "x"}}"#;
        let (e, ..) = ask("https://api.example.com/v1", "m", 401, body);
        assert_eq!(
            e.unwrap_err(),
            "HTTP 401 from api.example.com: Incorrect API key: [redacted] (invalid_api_key)"
        );
        let (e, ..) = ask(
            "https://api.example.com/v1",
            "m",
            200,
            "data: {\"error\": {\"message\": \"overloaded\"}}\n\n",
        );
        assert_eq!(e.unwrap_err(), "api.example.com error: overloaded");
    }

    #[test]
    fn coordinates_follow_the_model() {
        assert_eq!(model_space("google/gemini-3.1-flash-lite"), Space::Norm1000);
        assert_eq!(model_space("qwen/qwen3-vl-32b"), Space::Norm1000);
        assert_eq!(model_space("qwen2.5-vl-72b"), Space::Pixels);
        assert_eq!(model_space("gpt-6.1"), Space::Pixels);
    }
}
