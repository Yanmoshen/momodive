//! Connecting Codex and Claude Code to momodive's MCP server, with their own
//! commands (`codex mcp add`, `claude mcp add --scope user`): their settings
//! files are theirs to write. Nothing runs until the user clicks.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

/// The name momodive has in their lists.
const NAME: &str = "momodive";
/// The MCP server, next to this program.
pub const SERVER_EXE: &str = "momodive.exe";
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Codex,
    Claude,
}

impl Client {
    pub fn from_id(id: &str) -> Option<Client> {
        match id {
            "codex" => Some(Client::Codex),
            "claude" => Some(Client::Claude),
            _ => None,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Client::Codex => "codex",
            Client::Claude => "claude",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Client::Codex => "Codex",
            Client::Claude => "Claude Code",
        }
    }

    /// The arguments for each action, after the program's own name.
    fn args(self, action: Action, server: &Path) -> Vec<OsString> {
        let words: &[&str] = match (self, action) {
            (Client::Codex, Action::Get) => &["mcp", "get", NAME, "--json"],
            (Client::Codex, Action::Add) => &["mcp", "add", NAME, "--"],
            (Client::Codex, Action::Remove) => &["mcp", "remove", NAME],
            (Client::Claude, Action::Get) => &["mcp", "get", NAME],
            (Client::Claude, Action::Add) => &["mcp", "add", "--scope", "user", NAME, "--"],
            (Client::Claude, Action::Remove) => &["mcp", "remove", "--scope", "user", NAME],
        };
        let mut args: Vec<OsString> = words.iter().map(OsString::from).collect();
        if action == Action::Add {
            args.push(server.as_os_str().to_owned());
        }
        args
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Get,
    Add,
    Remove,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConnView {
    pub id: &'static str,
    pub name: &'static str,
    pub installed: bool,
    pub connected: bool,
    /// Connected, but to a momodive in another folder.
    pub elsewhere: bool,
    pub note: String,
}

/// The program on PATH, as Windows would find it from a command prompt,
/// without the working directory.
pub fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let exts: Vec<String> = exts
        .split(';')
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), ".exe" | ".cmd" | ".bat" | ".com"))
        .collect();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Where this program's MCP server is.
pub fn server_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(SERVER_EXE))
}

struct Ran {
    ok: bool,
    out: String,
}

fn run(program: &Path, args: &[OsString]) -> Result<Ran, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Somewhere no project's settings apply.
    command.current_dir(std::env::temp_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|_| "没能运行它的命令。".to_string())?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(s) = stdout.as_mut() {
            let _ = s.read_to_string(&mut out);
        }
        if let Some(s) = stderr.as_mut() {
            let _ = s.read_to_string(&mut out);
        }
        out
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|_| "没能运行它的命令。".to_string())? {
            break status;
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("它的命令运行太久没有结束，已取消。".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok(Ran {
        ok: status.success(),
        out: reader.join().unwrap_or_default(),
    })
}

/// Whether `out` names this very server.
fn names_server(out: &str, server: &Path) -> bool {
    let norm = |s: &str| s.replace("\\\\", "\\").replace('/', "\\").to_lowercase();
    norm(out).contains(&norm(&server.to_string_lossy()))
}

pub fn status(client: Client) -> ConnView {
    let mut view = ConnView {
        id: client.id(),
        name: client.name(),
        installed: false,
        connected: false,
        elsewhere: false,
        note: String::new(),
    };
    let Some(program) = find(client.id()) else {
        view.note = format!("这台电脑上没有找到 {}。", client.name());
        return view;
    };
    view.installed = true;
    let server = server_path().unwrap_or_default();
    match run(&program, &client.args(Action::Get, &server)) {
        Ok(ran) if ran.ok => {
            view.connected = true;
            view.elsewhere = !names_server(&ran.out, &server);
            view.note = if view.elsewhere {
                "已接上，但用的是另一个文件夹里的 momodive。点“改接到这里”可换成本程序旁边的那个。".into()
            } else {
                "已接上。在里面可以直接让它操作 Windows 窗口。".into()
            };
        }
        Ok(_) => view.note = "还没接上。".into(),
        Err(e) => view.note = format!("没能查到状态：{e}"),
    }
    view
}

pub fn connect(client: Client) -> Result<ConnView, String> {
    let program = find(client.id()).ok_or_else(|| format!("这台电脑上没有找到 {}，请先安装它。", client.name()))?;
    let server = server_path().filter(|p| p.is_file()).ok_or_else(|| {
        format!("没有找到 momodive 的服务程序（{SERVER_EXE}）。请把它和本程序放在同一个文件夹里，然后再试。")
    })?;
    // Added once only: a connection to elsewhere is replaced.
    let now = status(client);
    if now.connected {
        if !now.elsewhere {
            return Ok(now);
        }
        let _ = run(&program, &client.args(Action::Remove, &server));
    }
    let ran = run(&program, &client.args(Action::Add, &server))?;
    let view = status(client);
    if !ran.ok && !view.connected {
        return Err(format!(
            "{} 没有接受这次连接。请确认它能正常打开，然后再试一次。",
            client.name()
        ));
    }
    Ok(view)
}

pub fn disconnect(client: Client) -> Result<ConnView, String> {
    let program = find(client.id()).ok_or_else(|| format!("这台电脑上没有找到 {}。", client.name()))?;
    let server = server_path().unwrap_or_default();
    let _ = run(&program, &client.args(Action::Remove, &server))?;
    let view = status(client);
    if view.connected {
        return Err(format!(
            "{} 里的 momodive 没能断开。它可能是在某个项目里单独接上的，需要在那个项目里断开。",
            client.name()
        ));
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn their_own_commands_at_user_level() {
        let server = Path::new(r"D:\apps\momodive\momodive.exe");
        let line = |c: Client, a| {
            c.args(a, server)
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            line(Client::Claude, Action::Add),
            r"mcp add --scope user momodive -- D:\apps\momodive\momodive.exe"
        );
        assert_eq!(
            line(Client::Codex, Action::Add),
            r"mcp add momodive -- D:\apps\momodive\momodive.exe"
        );
        assert_eq!(line(Client::Claude, Action::Remove), "mcp remove --scope user momodive");
        assert_eq!(line(Client::Codex, Action::Get), "mcp get momodive --json");
        assert!(names_server(
            r#"{"command":"D:\\Apps\\momodive\\momodive.exe"}"#,
            server
        ));
        assert!(!names_server(r#"{"command":"C:\\other\\momodive.exe"}"#, server));
    }
}
