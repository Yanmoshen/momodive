//! `momodive`: the MCP server for Codex and Claude Code, over stdio.
//!
//! The protocol is the official SDK's (`rmcp`). The tools are those of
//! Freefall's own MCP server (`mcp/__init__.py`); what they do is in
//! `momodive_core::service`.

#[cfg(not(windows))]
compile_error!("momodive runs on Windows only");

mod server;
mod stdin;
mod tools;

use std::process::ExitCode;

use momodive_windows::win;
use rmcp::ServiceExt;

const HELP: &str = "momodive is an MCP server: Codex or Claude Code starts it and talks to it over stdin and stdout.

  claude mcp add --scope user momodive -- <path to momodive.exe>
  codex mcp add momodive -- <path to momodive.exe>";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--version" | "-V") => {
            println!("momodive {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some(_) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
    }
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // stdout belongs to the protocol.
            eprintln!("momodive: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Serve until the client closes stdin, then let go of everything.
fn serve() -> Result<(), String> {
    let service = win::service();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start: {e}"))?;
    let served = runtime.block_on(async {
        let transport = (stdin::Stdin::new(service.clone()), tokio::io::stdout());
        let running = server::Server::new(service.clone())
            .serve(transport)
            .await
            .map_err(|e| e.to_string())?;
        running.waiting().await.map_err(|e| e.to_string())?;
        Ok(())
    });
    service.shut_down();
    // A call still waiting for something must not keep the process alive.
    runtime.shutdown_background();
    served
}
