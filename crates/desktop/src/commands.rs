//! What the page can ask for. Every command runs off the window's thread:
//! the engine and the network can take a while, and the page must stay
//! responsive, the stop button above all.
//!
//! Answers are made for the screen: Chinese words, no keys, no English from
//! the core outside the folded details.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use momodive_core::Mode;
use momodive_core::model::config::{ModelConfig, Role};
use momodive_core::model::probe;
use momodive_core::model::{Http, Space};
use momodive_core::service::{Service, TaskStatus};
use serde::Serialize;
use tauri::State;

use crate::connect::{self, Client, ConnView};
use crate::settings::{self, Doc, ModelsForm, ModelsView, RoleForm};
use crate::words::{self, Ending, Said};

pub struct App {
    pub service: Service,
    pub http: Arc<dyn Http>,
    /// One change of the settings file at a time.
    pub saving: Arc<Mutex<()>>,
}

/// Run blocking work on a thread of its own and wait for it there.
async fn off_thread<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> Result<R, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| "程序内部出错，这次操作没有完成。请再试一次。".to_string())
}

fn role(name: &str) -> Result<Role, String> {
    match name {
        "planner" => Ok(Role::Planner),
        "decider" => Ok(Role::Decider),
        _ => Err("不认识的模型类别。".into()),
    }
}

#[derive(Serialize)]
pub struct Overview {
    /// A planner model is set and usable.
    pub ready: bool,
    pub real_input: bool,
    pub problem: Option<String>,
    pub path: String,
    pub portable: bool,
    pub version: &'static str,
}

#[tauri::command]
pub async fn overview() -> Result<Overview, String> {
    off_thread(|| {
        let doc = Doc::open()?;
        let config = doc.config();
        let ready = config
            .as_ref()
            .is_some_and(|c| matches!(c.model(Role::Planner), Ok(Some(_))));
        Ok(Overview {
            ready,
            real_input: config.as_ref().map_or(doc.real_input(), |c| c.real_input()),
            problem: doc.problem(),
            path: doc.path.display().to_string(),
            portable: doc.portable,
            version: env!("CARGO_PKG_VERSION"),
        })
    })
    .await?
}

#[tauri::command]
pub async fn load_models() -> Result<ModelsView, String> {
    off_thread(|| Ok(Doc::open()?.models_view())).await?
}

#[tauri::command]
pub async fn save_models(app: State<'_, App>, form: ModelsForm) -> Result<ModelsView, String> {
    let saving = app.saving.clone();
    off_thread(move || {
        let _one = saving.lock().unwrap_or_else(PoisonError::into_inner);
        let mut doc = Doc::open()?;
        doc.set_models(&form)?;
        doc.save()?;
        Ok(Doc::open()?.models_view())
    })
    .await?
}

#[tauri::command]
pub async fn list_models(app: State<'_, App>, which: String, form: RoleForm) -> Result<Vec<String>, String> {
    let http = app.http.clone();
    off_thread(move || {
        let role = role(&which)?;
        let doc = Doc::open()?;
        let (url, key) = settings::trial(&doc, role, &form)?;
        probe::list(&url, &key, &*http).map_err(|p| {
            let said = words::problem_words(&p);
            format!(
                "没能读取模型列表：{}{} 也可以直接手动填写模型名。",
                said.title, said.detail
            )
        })
    })
    .await?
}

#[tauri::command]
pub async fn test_model(app: State<'_, App>, which: String, form: RoleForm) -> Result<Said, String> {
    let http = app.http.clone();
    off_thread(move || {
        let role = role(&which)?;
        let doc = Doc::open()?;
        let (url, key) = settings::trial(&doc, role, &form)?;
        let model = form.model.trim();
        if model.is_empty() {
            return Err("请先填写模型名。".to_string());
        }
        let config = ModelConfig {
            url,
            model: model.to_string(),
            key,
            space: match form.coordinates.as_str() {
                "pixels" => Some(Space::Pixels),
                "norm1000" => Some(Space::Norm1000),
                _ => None,
            },
            max_tokens: 600,
            reasoning_effort: String::new(),
            think: false,
            extra_body: Default::default(),
        };
        Ok(words::check_words(&probe::check(config, http)))
    })
    .await?
}

#[tauri::command]
pub async fn set_real_input(app: State<'_, App>, on: bool) -> Result<bool, String> {
    let saving = app.saving.clone();
    off_thread(move || {
        let _one = saving.lock().unwrap_or_else(PoisonError::into_inner);
        let mut doc = Doc::open()?;
        doc.set_real_input(on);
        doc.save()?;
        Ok(Doc::open()?.real_input())
    })
    .await?
}

#[tauri::command]
pub async fn connections() -> Result<Vec<ConnView>, String> {
    off_thread(|| {
        let codex = std::thread::spawn(|| connect::status(Client::Codex));
        let claude = connect::status(Client::Claude);
        let codex = codex.join().map_err(|_| "没能查到连接状态。".to_string())?;
        Ok(vec![codex, claude])
    })
    .await?
}

#[tauri::command]
pub async fn set_connection(client: String, on: bool) -> Result<ConnView, String> {
    off_thread(move || {
        let client = Client::from_id(&client).ok_or("不认识的程序。")?;
        if on {
            connect::connect(client)
        } else {
            connect::disconnect(client)
        }
    })
    .await?
}

#[derive(Serialize)]
pub struct WindowView {
    pub id: i64,
    pub app: String,
    pub title: String,
    pub note: String,
    pub usable: bool,
}

#[tauri::command]
pub async fn windows(app: State<'_, App>) -> Result<Vec<WindowView>, String> {
    let service = app.service.clone();
    off_thread(move || {
        let me = std::process::id();
        let list = service.windows().map_err(|e| words::error(&e))?;
        Ok(list
            .into_iter()
            .filter(|w| w.owner.pid != me)
            .map(|w| {
                let mut notes = Vec::new();
                if w.minimized {
                    notes.push("已最小化");
                }
                if w.hosts_agent {
                    notes.push("运行 AI 的窗口，不能操作");
                }
                if w.terminal {
                    notes.push("命令行窗口");
                }
                WindowView {
                    id: w.id,
                    usable: !w.hosts_agent,
                    app: w.app,
                    title: w.title,
                    note: notes.join("，"),
                }
            })
            .collect())
    })
    .await?
}

#[tauri::command]
pub async fn start_task(app: State<'_, App>, window: i64, text: String, drive: bool) -> Result<u64, String> {
    let service = app.service.clone();
    off_thread(move || {
        let mode = if drive { Mode::Drive } else { Mode::Background };
        service
            .start_task(window, text, Some(mode))
            .map_err(|e| words::error(&e))
    })
    .await?
}

#[derive(Serialize)]
pub struct StepView {
    pub kind: &'static str,
    pub text: String,
}

#[derive(Serialize)]
pub struct TaskView {
    pub id: u64,
    pub window: i64,
    pub text: String,
    pub drive: bool,
    pub running: bool,
    pub seconds: u64,
    pub steps: Vec<StepView>,
    pub ending: Option<Ending>,
    /// The window at the end, as a `data:` address.
    pub image: Option<String>,
}

fn task_view(t: TaskStatus, with_image: bool) -> TaskView {
    let steps = t
        .steps
        .iter()
        .filter_map(|s| words::step(s))
        .map(|(kind, text)| StepView { kind, text })
        .collect();
    let image = t
        .outcome
        .as_ref()
        .and_then(|o| o.after.as_ref())
        .filter(|_| with_image)
        .map(|after| format!("data:image/jpeg;base64,{}", momodive_core::model::base64(&after.jpeg)));
    TaskView {
        id: t.id,
        window: t.window,
        text: t.text,
        drive: t.mode == Mode::Drive,
        running: t.outcome.is_none(),
        seconds: t.elapsed.as_secs(),
        steps,
        ending: t.outcome.as_ref().map(words::ending),
        image,
    }
}

/// How a task stands now. Never waits.
#[tauri::command]
pub async fn task(app: State<'_, App>, id: u64, image: bool) -> Result<TaskView, String> {
    let service = app.service.clone();
    off_thread(move || {
        service
            .task_status(id, Duration::ZERO)
            .map(|t| task_view(t, image))
            .map_err(|e| words::error(&e))
    })
    .await?
}

/// The newest task, to pick up where the page left off.
#[tauri::command]
pub async fn last_task(app: State<'_, App>) -> Result<Option<TaskView>, String> {
    let service = app.service.clone();
    off_thread(move || service.tasks().pop().map(|t| task_view(t, true))).await
}

#[tauri::command]
pub async fn stop(app: State<'_, App>) -> Result<String, String> {
    let service = app.service.clone();
    off_thread(move || {
        let released = service.stop().map_err(|e| words::error(&e))?;
        Ok(words::released(&released))
    })
    .await?
}

#[tauri::command]
pub async fn resume(app: State<'_, App>) -> Result<(), String> {
    let service = app.service.clone();
    off_thread(move || service.resume().map_err(|e| words::error(&e))).await?
}
