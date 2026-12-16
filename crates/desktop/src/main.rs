//! momodive's desktop app: pick a window, say what to do in it, and set up
//! the models and the connections to Codex and Claude Code.
//!
//! The page is local (`ui/`), and asks for everything through the commands
//! in [`commands`]. Tasks run in the same core as the MCP server's
//! ([`momodive_core::service`]), with the same safety checks.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("momodive runs on Windows only");

mod commands;
mod connect;
mod settings;
mod words;

use std::path::PathBuf;
use std::sync::Arc;

use momodive_core::model::config::{Config, Source};
use momodive_windows::win;
use tauri::{RunEvent, WebviewUrl, WebviewWindowBuilder};

/// In portable use the browser's own data stays in the program's folder too.
fn portable_data() -> Option<PathBuf> {
    let location = Config::locate()?;
    (location.from == Source::Portable).then(|| location.path.parent().map(|d| d.join("momodive-data")))?
}

/// Only the app's own pages: no link or script takes the window elsewhere.
fn own_page(url: &tauri::Url) -> bool {
    matches!(url.scheme(), "tauri") || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"))
}

fn main() {
    let service = win::service();
    let state = commands::App {
        service: service.clone(),
        http: Arc::new(win::http::WinHttp::default()),
        saving: Arc::default(),
    };
    let built = tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::overview,
            commands::load_models,
            commands::save_models,
            commands::list_models,
            commands::test_model,
            commands::set_real_input,
            commands::connections,
            commands::set_connection,
            commands::windows,
            commands::start_task,
            commands::task,
            commands::last_task,
            commands::stop,
            commands::resume,
        ])
        .setup(|app| {
            let mut window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("momodive")
                .inner_size(1080.0, 760.0)
                .min_inner_size(480.0, 480.0)
                .center()
                .on_navigation(own_page);
            if let Some(dir) = portable_data() {
                window = window.data_directory(dir);
            }
            window.build()?;
            Ok(())
        })
        .build(tauri::generate_context!());
    match built {
        Ok(app) => app.run(move |_, event| {
            // Closing never leaves a task running or a key held down.
            if let RunEvent::Exit = event {
                service.shut_down();
            }
        }),
        Err(_) => {
            service.shut_down();
            std::process::exit(1);
        }
    }
}
