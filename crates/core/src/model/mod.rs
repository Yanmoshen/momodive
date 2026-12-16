//! The models behind momodive: the planner, which writes command lines, and
//! the decider, which judges whether a task is done. Any server that speaks
//! OpenAI's `/chat/completions` works for either; see [`config`].
//!
//! Follows Freefall's `providers/` and `decide/`.

pub mod config;
pub mod decide;
pub mod openai_compatible;
pub mod probe;
pub mod redact;
mod sse;

use config::Url;

/// How a model writes `X Y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// Pixels of the image.
    Pixels,
    /// A 0-1000 grid over the image, as Gemini and Qwen3-VL do.
    Norm1000,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
}

/// One question to a model. The images go with the last message.
#[derive(Debug, Clone)]
pub struct Request {
    pub messages: Vec<Message>,
    /// JPEG files.
    pub images: Vec<Vec<u8>>,
    pub max_tokens: u32,
}

pub trait Provider: Send + Sync {
    /// `gemini-3.1-flash-lite at openrouter.ai`, for reports.
    fn name(&self) -> String;
    fn space(&self) -> Space;
    /// Send the request and pass on the reply's text as it arrives, until it
    /// ends or `on_text` returns false. Errors never hold a key.
    fn stream(&self, request: &Request, on_text: &mut dyn FnMut(&str) -> bool) -> Result<(), String>;
}

/// HTTP requests. The OS does them (WinHTTP on Windows), TLS and proxy
/// included.
pub trait Http: Send + Sync {
    /// `on_data` gets the status and each part of the body as it arrives, and
    /// returns false to stop reading. Returns the status. Redirects are not
    /// followed, and errors never hold a header.
    fn post(
        &self,
        url: &Url,
        headers: &[(&str, String)],
        body: &[u8],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String>;

    /// One HTTP GET, the same way as [`Http::post`].
    fn get(
        &self,
        url: &Url,
        headers: &[(&str, String)],
        on_data: &mut dyn FnMut(u16, &[u8]) -> bool,
    ) -> Result<u16, String> {
        let _ = (url, headers, on_data);
        Err("this connection cannot read lists".into())
    }
}

/// Standard base64 with padding, for images in JSON.
pub fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = u32::from_be_bytes([0, c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)]);
        for i in 0..4 {
            out.push(if i <= c.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc() {
        for (raw, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
        ] {
            assert_eq!(base64(raw.as_bytes()), text);
        }
        assert_eq!(base64(&[0xff, 0xef, 0xbe]), "/+++");
    }
}
