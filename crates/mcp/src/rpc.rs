//! MCP over stdio: one JSON-RPC message per line, and nothing else on stdout.
//!
//! Both kinds of clients are served: those that open with `initialize` (up to
//! revision 2025-11-25) and those that send their version with every request
//! (2026-07-28). A tool call is answered when its work is done, so a long one
//! does not hold up the next message.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use momodive_core::model::base64;
use serde_json::{Value, json};

use crate::lock;
use crate::server::Server;
use crate::tools;

/// The revision without a handshake.
const MODERN: &str = "2026-07-28";
/// Revisions with one, newest first.
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;

pub enum Content {
    Text(String),
    Jpeg(Vec<u8>),
}

/// What a tool gives back. An error goes to the model, so it says what to do.
pub type ToolResult = Result<Vec<Content>, String>;

/// Tool calls that are not answered yet, and how to stop each.
#[derive(Default)]
pub struct Requests {
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl Requests {
    fn open(self: &Arc<Self>, id: Value, modern: bool) -> Reply {
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&self.active).insert(id.to_string(), cancel.clone());
        Reply {
            requests: self.clone(),
            id,
            modern,
            cancel,
            sent: false,
        }
    }

    /// The client gave up on a request: stop it, and do not answer it.
    fn cancel(&self, id: &Value) {
        if let Some(flag) = lock(&self.active).remove(&id.to_string()) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Stop what is being done. Every call still gets its answer.
    pub fn stop(&self) {
        for flag in lock(&self.active).values() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// The answer to one tool call. Dropped without one (the engine stopped), it
/// says so, so the client never waits for nothing.
pub struct Reply {
    requests: Arc<Requests>,
    id: Value,
    modern: bool,
    pub cancel: Arc<AtomicBool>,
    sent: bool,
}

impl Reply {
    pub fn send(mut self, result: ToolResult) {
        self.answer(result);
    }

    fn answer(&mut self, result: ToolResult) {
        self.sent = true;
        if lock(&self.requests.active).remove(&self.id.to_string()).is_none() {
            return; // cancelled
        }
        let failed = result.is_err();
        let content: Vec<Value> = result
            .unwrap_or_else(|e| vec![Content::Text(e)])
            .into_iter()
            .map(|c| match c {
                Content::Text(text) => json!({"type": "text", "text": text}),
                Content::Jpeg(data) => json!({"type": "image", "data": base64(&data), "mimeType": "image/jpeg"}),
            })
            .collect();
        respond(&self.id, self.modern, json!({"content": content, "isError": failed}));
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if !self.sent {
            self.answer(Err(
                "momodive's engine stopped while working on this. It starts again with the next call; observe the \
                 window before going on"
                    .into(),
            ));
        }
    }
}

/// Serve until the client closes stdin.
pub fn serve(server: &Server) {
    let mut stdin = std::io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        match stdin.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = line.trim_ascii();
        if text.is_empty() {
            continue;
        }
        match serde_json::from_slice(text) {
            Ok(message) => handle(server, &message),
            Err(_) => fail(&Value::Null, PARSE_ERROR, "not valid JSON", None),
        }
    }
    server.shut_down();
}

fn handle(server: &Server, message: &Value) {
    let params = &message["params"];
    let id = match message.get("id") {
        Some(id) if id.is_string() || id.is_number() => id,
        Some(_) => return fail(&Value::Null, INVALID_REQUEST, "the id is not a string or number", None),
        None => {
            if message["method"] == "notifications/cancelled" {
                server.requests.cancel(&params["requestId"]);
            }
            return;
        }
    };
    let Some(method) = message["method"].as_str() else {
        // An answer, although momodive asks the client nothing.
        if message.get("result").is_none() && message.get("error").is_none() {
            fail(id, INVALID_REQUEST, "no method", None);
        }
        return;
    };
    let meta = &params["_meta"];
    let modern = match meta.get(META_VERSION) {
        None => false,
        Some(v) if v == MODERN => true,
        Some(v) => {
            let data = json!({"supported": [MODERN], "requested": v});
            return fail(id, UNSUPPORTED_VERSION, "Unsupported protocol version", Some(data));
        }
    };
    if modern && !meta[META_CAPABILITIES].is_object() {
        return fail(id, INVALID_PARAMS, &format!("_meta has no {META_CAPABILITIES}"), None);
    }
    let capabilities = json!({"tools": {}});
    match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str();
            let version = LEGACY.into_iter().find(|v| asked == Some(v)).unwrap_or(LEGACY[0]);
            respond(
                id,
                false,
                json!({
                    "protocolVersion": version,
                    "capabilities": capabilities,
                    "serverInfo": server_info(),
                    "instructions": tools::INSTRUCTIONS,
                }),
            );
        }
        "server/discover" if modern => respond(
            id,
            modern,
            cacheable(json!({
                "supportedVersions": [MODERN],
                "capabilities": capabilities,
                "instructions": tools::INSTRUCTIONS,
            })),
        ),
        "ping" => respond(id, modern, json!({})),
        "tools/list" => {
            let list = json!({"tools": tools::list()});
            respond(id, modern, if modern { cacheable(list) } else { list });
        }
        "tools/call" => match params["name"].as_str() {
            Some(name) if tools::exists(name) => {
                let reply = server.requests.open(id.clone(), modern);
                server.call(name, params["arguments"].clone(), reply);
            }
            name => {
                let what = format!("Unknown tool: {}", name.unwrap_or("(no name)"));
                fail(id, INVALID_PARAMS, &what, None);
            }
        },
        _ => fail(id, METHOD_NOT_FOUND, &format!("Method not found: {method}"), None),
    }
}

fn server_info() -> Value {
    json!({"name": "momodive", "version": env!("CARGO_PKG_VERSION")})
}

/// The same for everyone until momodive is updated.
fn cacheable(mut result: Value) -> Value {
    result["ttlMs"] = json!(3_600_000);
    result["cacheScope"] = json!("public");
    result
}

fn respond(id: &Value, modern: bool, mut result: Value) {
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({META_SERVER: server_info()});
    }
    write(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn fail(id: &Value, code: i64, message: &str, data: Option<Value>) {
    let mut error = json!({"code": code, "message": message});
    if let Some(data) = data {
        error["data"] = data;
    }
    write(&json!({"jsonrpc": "2.0", "id": id, "error": error}));
}

/// One line. A client that is gone also closes stdin, which ends [`serve`].
fn write(message: &Value) {
    let line = format!("{message}\n");
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
}
