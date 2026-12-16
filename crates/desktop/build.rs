//! Only the commands listed here can be called from the page, and only with
//! the permissions that capabilities/main.json grants.

const COMMANDS: &[&str] = &[
    "overview",
    "load_models",
    "save_models",
    "list_models",
    "test_model",
    "set_real_input",
    "connections",
    "set_connection",
    "windows",
    "start_task",
    "task",
    "last_task",
    "stop",
    "resume",
];

fn main() {
    let attributes = tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    tauri_build::try_build(attributes).expect("the Tauri build step failed");
}
