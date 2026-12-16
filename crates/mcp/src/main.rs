//! `momodive`: the MCP server for Codex and Claude Code, over stdio.
//!
//! The tools are those of Freefall's own MCP server (`mcp/__init__.py`), with
//! the window named in every call, because momodive works on one window
//! instead of the whole screen. Everything they do is in `momodive-core`.

#[cfg(not(windows))]
compile_error!("momodive runs on Windows only");

mod rpc;
mod server;
mod tools;

use std::sync::{Mutex, MutexGuard, PoisonError};

const HELP: &str = "momodive is an MCP server: Codex or Claude Code starts it and talks to it over stdin and stdout.

  claude mcp add momodive -- <path to momodive.exe>
  codex mcp add momodive -- <path to momodive.exe>";

fn main() {
    match std::env::args().nth(1).as_deref() {
        None => rpc::serve(&server::Server::new(momodive_windows::win::service())),
        Some("--version" | "-V") => println!("momodive {}", env!("CARGO_PKG_VERSION")),
        Some(_) => println!("{HELP}"),
    }
}

/// A panic on another thread does not make the data behind a lock unusable.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
