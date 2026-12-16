//! What the core says, in plain Chinese for people who are not engineers.
//!
//! The core answers in English for the models and the MCP clients. The
//! screen shows none of that English: known messages get their own words, and
//! anything else a general sentence, with the original kept for "details"
//! that the screen folds away.

use momodive_core::brain::{Outcome, Status};
use momodive_core::model::probe::{Check, Network, Problem, classify};
use serde::Serialize;

/// A message for the screen: what happened and what to do.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Said {
    /// `good`, `warn` or `bad`.
    pub level: &'static str,
    pub title: String,
    pub detail: String,
    /// The core's own words, for the folded "details".
    pub raw: String,
}

impl Said {
    fn new(level: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Said {
        Said {
            level,
            title: title.into(),
            detail: detail.into(),
            raw: String::new(),
        }
    }
}

/// An error from the core, as one sentence or two.
pub fn error(e: &str) -> String {
    let said = explain(e);
    if said.detail.is_empty() {
        said.title
    } else {
        format!("{}{}", said.title, said.detail)
    }
}

/// An error from the core, with what to do.
pub fn explain(e: &str) -> Said {
    let lower = e.to_lowercase();
    let has = |w: &str| lower.contains(w);
    let mut said = if lower.starts_with("task ") && has("is running") {
        Said::new("warn", "现在有任务在运行。", "等它结束，或先点“停止”。")
    } else if has("the task is empty") {
        Said::new("warn", "还没写要做的事。", "请在输入框里用一句话写下要做什么。")
    } else if has("real mouse and keyboard input is off") {
        Said::new(
            "warn",
            "前台模式没有打开。",
            "请先到左侧“设置”里打开前台模式，或改用后台模式。",
        )
    } else if has("esc monitor") || has("needs the esc") {
        Said::new(
            "bad",
            "急停监听没能启动，为了安全，这次没有执行。",
            "连按两次 Esc 停止全部操作需要这个监听。请关掉本程序再打开，然后重试。",
        )
    } else if has("pressed esc twice") {
        Said::new(
            "warn",
            "你连按了两次 Esc，所有操作都已停下。",
            "确认要继续时，点“继续使用”。",
        )
    } else if has("another momodive agent is acting") {
        Said::new(
            "warn",
            "另一个 momodive 正在操作这台电脑（比如 Codex 或 Claude Code 发起的）。",
            "请先让它停下（连按两次 Esc），再试一次。",
        )
    } else if has("acting lock") {
        Said::new(
            "bad",
            "momodive 没能建立它的操作锁，为了安全，这次没有执行。",
            "请检查用户文件夹（AppData）是否可以写入，然后再试一次。",
        )
    } else if has("no planner model") || e.contains("还没有设置规划模型") {
        Said::new("warn", "还没设置规划模型。", "请在左侧点“模型”，填好规划模型后再开始。")
    } else if let Some(rest) = e.strip_prefix("the planner model failed: ") {
        model_failed(rest, "规划模型")
    } else if has("the settings file") || has("models.") || has("base_url") || has("api_key") {
        Said::new(
            "bad",
            "设置有问题，任务没有开始。",
            "请在左侧点“模型”检查各项并重新保存。",
        )
    } else if has("there is no window") || has("window is closed") || has("cannot be seen any more") {
        Said::new("warn", "找不到这个窗口了，它可能已经关闭。", "请点“刷新”重新选择窗口。")
    } else if has("belongs to another app") {
        Said::new("warn", "这个窗口已经换成别的程序了。", "请点“刷新”重新选择窗口。")
    } else if has("engine stopped") {
        Said::new(
            "bad",
            "负责看屏幕和操作的部分意外停止了。",
            "下次操作时它会自动重新启动。请先看看那个窗口现在的样子，再决定要不要重做。",
        )
    } else if has("cannot start here") || has("com:") {
        Said::new(
            "bad",
            "这台电脑上无法启动看屏幕和操作窗口的功能。",
            "请确认是 Windows 10 或更新的系统，然后重启本程序再试。",
        )
    } else if has("there is no task") {
        Said::new("warn", "找不到这个任务，它可能太旧，已经清掉了。", "")
    } else if has("interrupted") {
        Said::new("warn", "你动了鼠标或键盘，任务先停下了。", "需要的话可以再开始一次。")
    } else if lower.starts_with("stopped") {
        Said::new("warn", "已停止。", "")
    } else {
        Said::new(
            "bad",
            "出了点问题，没能完成。",
            "可以再试一次。如果一直这样，请把“详细信息”里的内容发给开发者。",
        )
    };
    said.raw = e.to_string();
    said
}

/// A model call's error: `HTTP 401 from host: why`, `host error: why`, or
/// `host: why` for the network.
pub fn model_failed(rest: &str, who: &str) -> Said {
    let problem = if let Some(http) = rest.strip_prefix("HTTP ") {
        let status = http.split_whitespace().next().and_then(|s| s.parse().ok());
        let why = http.split_once(": ").map_or("", |(_, why)| why);
        classify(status, why)
    } else if rest.contains(" error: ") {
        classify(None, rest)
    } else {
        Problem::Unreachable(network(rest))
    };
    let mut said = problem_words(&problem);
    said.title = format!("{who}出错了：{}", said.title);
    said.raw = rest.to_string();
    said
}

fn network(text: &str) -> Network {
    let t = text.to_lowercase();
    if t.contains("name was not found") {
        Network::NameNotFound
    } else if t.contains("could not connect") {
        Network::CannotConnect
    } else if t.contains("in time") {
        Network::Timeout
    } else if t.contains("certificate") {
        Network::Certificate
    } else if t.contains("broke") {
        Network::Broken
    } else {
        Network::Other
    }
}

/// The words for a problem with a model server.
pub fn problem_words(p: &Problem) -> Said {
    match p {
        Problem::BadKey => Said::new(
            "bad",
            "密钥不对。",
            "服务拒绝了这个密钥，或这个密钥没有使用权限。请到服务商网站重新复制密钥，填好后再试。",
        ),
        Problem::NoModel => Said::new(
            "bad",
            "这个服务上没有这个模型。",
            "请检查模型名的拼写，或点“读取模型列表”从中选一个。",
        ),
        Problem::NoVision => Said::new(
            "bad",
            "这个模型不能看图。",
            "momodive 要让模型看窗口截图，请换一个能看图的模型（通常名字里带 vl、vision 或是多模态模型）。",
        ),
        Problem::WrongAddress => Said::new(
            "bad",
            "地址能连上，但不是可用的模型接口。",
            "请核对服务地址，它通常以 /v1 结尾，例如 https://api.example.com/v1",
        ),
        Problem::Quota => Said::new(
            "warn",
            "服务暂时不让用：额度用完或请求太频繁。",
            "请到服务商网站查看余额，或过一会儿再试。",
        ),
        Problem::ServerError(_) => Said::new("warn", "服务那边出错了。", "这通常是暂时的，请过一会儿再试。"),
        Problem::Unreachable(n) => {
            let detail = match n {
                Network::NameNotFound => "找不到这个地址。请检查服务地址有没有写错，以及这台电脑能不能上网。",
                Network::CannotConnect => "连不上这个地址。请检查地址和端口；如果是本机上的服务，请确认它已经启动。",
                Network::Timeout => "等了很久没有回应。请检查网络，或稍后再试。",
                Network::Certificate => "这个地址的安全证书不被信任。请确认地址正确；公司网络可能需要联系管理员。",
                Network::Broken => "连接中途断了。请检查网络后再试。",
                Network::Other => "网络出了问题。请检查地址和网络后再试。",
            };
            Said::new("bad", "地址连不上。", detail)
        }
        Problem::EmptyReply => Said::new(
            "warn",
            "连上了，但模型什么也没回答。",
            "请核对服务地址和模型名。有些会“先思考”的模型需要更久，可以再试一次。",
        ),
        Problem::Other(status, why) => {
            let mut said = Said::new(
                "bad",
                "服务拒绝了这次请求。",
                "请核对地址、密钥和模型名。如果都没问题，请把“详细信息”发给开发者。",
            );
            said.raw = match status {
                Some(s) => format!("HTTP {s}: {why}"),
                None => why.clone(),
            };
            said
        }
    }
}

/// The result of the test button.
pub fn check_words(check: &Check) -> Said {
    match check {
        Check::Works { saw_image: true } => Said::new("good", "能用。", "模型正确认出了测试图片的颜色，可以看图。"),
        Check::Works { saw_image: false } => Said::new(
            "warn",
            "能连上，模型也回答了，但它没认出测试图片的颜色。",
            "它可能看不清图片。可以先保存用一用；如果任务总做不好，请换一个能看图的模型。",
        ),
        Check::Failed(p) => problem_words(p),
    }
}

/// One step of a running task, or `None` for what is not worth showing.
pub fn step(line: &str) -> Option<(&'static str, String)> {
    let line = line.trim();
    // turn 2 of 6: 1280x800 -> model at host
    if let Some(rest) = line.strip_prefix("turn ") {
        let (n, of) = rest.split_once(" of ")?;
        let of = of.split(':').next().unwrap_or(of);
        let n: u32 = n.trim().parse().ok()?;
        let of: u32 = of.trim().parse().ok()?;
        return Some(("turn", format!("第 {n} 轮（最多 {of} 轮）：看窗口，想下一步")));
    }
    if let Some(text) = line.strip_prefix("say: ").or_else(|| line.strip_prefix("says: ")) {
        return Some(("say", format!("模型说：{}", unquote(text))));
    }
    if line.starts_with("interrupted") || line.starts_with("the user took over") {
        return Some(("wait", "你在用鼠标或键盘，等你停下再继续".into()));
    }
    if line.starts_with("done refused") {
        return Some(("check", "模型说做完了，但上一步没让窗口有变化，继续尝试".into()));
    }
    if let Some(rest) = line.strip_prefix("not done yet: step_done p=") {
        let p: f64 = rest.split_whitespace().next()?.parse().ok()?;
        return Some((
            "check",
            format!("决策模型认为还没做完（把握约 {:.0}%），继续", p * 100.0),
        ));
    }
    if let Some(p) = line
        .strip_prefix("step_done p=")
        .or_else(|| line.strip_prefix("decider: done with p="))
    {
        let p: f64 = p.trim().parse().ok()?;
        return Some(("check", format!("决策模型判断：已完成的把握约 {:.0}%", p * 100.0)));
    }
    if line.starts_with("decide step_done failed") || line.starts_with("decider failed") {
        return Some(("check", "决策模型这次没有给出判断".into()));
    }
    if line.starts_with("reply not trusted") || line.starts_with("reply incomplete") {
        return Some(("skip", "模型这次的回复不完整，这一轮先停下".into()));
    }
    if line.starts_with("provider error") {
        return Some(("fail", "调用模型出错了".into()));
    }
    if line.starts_with("rejected") {
        return Some(("skip", "模型写了一条无法执行的指令，已跳过".into()));
    }
    if let Some(rest) = line.strip_prefix("SKIPPED ") {
        let raw = rest.rsplit_once(": ").map_or(rest, |(raw, _)| raw);
        return Some(("skip", format!("跳过：{}（重复或不该做）", command(raw))));
    }
    // What the model wrote, and what is still to be seen happening.
    if line.starts_with("cmd ") || line.starts_with("model prose") || line.starts_with("ignored after done") {
        return None;
    }
    if let Some((raw, _)) = line.split_once(" -> ") {
        return Some(("act", command(raw)));
    }
    if let Some(i) = line.find(" failed: ") {
        return Some(("fail", format!("没做成：{}", command(&line[..i]))));
    }
    None
}

/// `'text'` or `"text"` as text.
fn unquote(text: &str) -> &str {
    let t = text.trim();
    for q in ['\'', '"'] {
        if let Some(inner) = t.strip_prefix(q).and_then(|t| t.strip_suffix(q)) {
            return inner;
        }
    }
    t
}

/// A command line the planner wrote, in words.
pub fn command(raw: &str) -> String {
    let raw = raw.trim();
    let (verb, rest) = raw.split_once(' ').unwrap_or((raw, ""));
    let rest = rest.trim();
    let quoted = |s: &str| {
        let s = s.trim();
        let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
        let short: String = s.chars().take(60).collect();
        let more = if s.chars().count() > 60 { "…" } else { "" };
        format!("“{short}{more}”")
    };
    let element = |s: &str| -> Option<(String, String)> {
        let s = s.strip_prefix('#')?;
        let (n, text) = s.split_once(' ').unwrap_or((s, ""));
        let n: u32 = n.parse().ok()?;
        Some((format!("第 {n} 个元素"), text.to_string()))
    };
    let numbers: Vec<&str> = rest.split_whitespace().collect();
    match verb.to_lowercase().as_str() {
        "press" => match element(rest) {
            Some((el, _)) => format!("点按{el}"),
            None => format!("按键 {}", keys(rest)),
        },
        "set" => match element(rest) {
            Some((el, text)) => format!("把{el}的内容改成 {}", quoted(&text)),
            None => "改写输入框".into(),
        },
        "type" => match element(rest) {
            Some((el, text)) => format!("在{el}里输入 {}", quoted(&text)),
            None => format!("输入 {}", quoted(rest)),
        },
        "focus" => match element(rest) {
            Some((el, _)) => format!("选中{el}"),
            None => "选中一个元素".into(),
        },
        "click" => {
            let button = match numbers.get(2).copied() {
                Some("right") => "右键",
                Some("middle") => "中键",
                _ => "",
            };
            let twice = if numbers.contains(&"x2") { "双击" } else { "点击" };
            format!(
                "{button}{twice}位置 ({}, {})",
                numbers.first().unwrap_or(&"?"),
                numbers.get(1).unwrap_or(&"?")
            )
        }
        "double" => format!(
            "双击位置 ({}, {})",
            numbers.first().unwrap_or(&"?"),
            numbers.get(1).unwrap_or(&"?")
        ),
        "move" => "移动指针".into(),
        "drag" => "拖动".into(),
        "scroll" => {
            let down = numbers.get(3).and_then(|d| d.parse::<f64>().ok()).unwrap_or(0.0);
            let side = numbers.get(2).and_then(|d| d.parse::<f64>().ok()).unwrap_or(0.0);
            if down > 0.0 {
                "向下滚动".into()
            } else if down < 0.0 {
                "向上滚动".into()
            } else if side != 0.0 {
                "左右滚动".into()
            } else {
                "滚动".into()
            }
        }
        "wait" => match rest.parse::<u32>() {
            Ok(ms) => format!("等待 {:.1} 秒", f64::from(ms) / 1000.0),
            Err(_) => "等待".into(),
        },
        "hold" => format!("按住 {}", keys(rest)),
        "release" if rest == "all" => "松开所有按键".into(),
        "release" => format!("松开 {}", keys(rest)),
        "inspect" | "zoom" => "放大查看一块区域".into(),
        _ => "执行一个操作".into(),
    }
}

/// `ctrl+s` as 「Ctrl+S」, with the names people know.
fn keys(text: &str) -> String {
    let names: Vec<String> = text
        .split('+')
        .map(|k| match k.trim().to_lowercase().as_str() {
            "return" | "enter" => "回车".to_string(),
            "escape" | "esc" => "Esc".to_string(),
            "space" => "空格".to_string(),
            "tab" => "Tab".to_string(),
            "backspace" | "delete" => "退格".to_string(),
            "forwarddelete" => "Delete".to_string(),
            "control" | "ctrl" => "Ctrl".to_string(),
            "option" | "alt" => "Alt".to_string(),
            "cmd" | "win" => "Win".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "mouse" => "鼠标键".to_string(),
            k => {
                let mut c = k.chars();
                c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
            }
        })
        .collect();
    format!("「{}」", names.join("+"))
}

/// How a task ended.
#[derive(Debug, Clone, Serialize)]
pub struct Ending {
    /// `done`, `asked`, `warn`, `esc` or `bad`.
    pub kind: &'static str,
    pub title: String,
    pub detail: String,
    /// What the model asks, for `asked`.
    pub question: String,
    pub raw: String,
}

pub fn ending(o: &Outcome) -> Ending {
    let summary = o.summary.trim();
    let model_said = |prefix: &str| {
        if summary.is_empty() || summary == "done" {
            String::new()
        } else if summary.starts_with("the decider judged") {
            "决策模型判断任务已经完成。".into()
        } else {
            format!("{prefix}{summary}")
        }
    };
    let mut error = o.error.clone().unwrap_or_default();
    // A stop says why in the summary.
    if o.status == Status::Stopped && error.is_empty() {
        error = summary.to_string();
    }
    let sure = o
        .verified
        .map(|p| format!("决策模型认为已完成的把握约 {:.0}%。", p * 100.0))
        .unwrap_or_default();
    let (kind, title, detail) = match o.status {
        Status::Done => ("done", "完成了。".to_string(), join(&model_said("模型说："), &sure)),
        Status::Asked => ("asked", "模型有问题要问你。".to_string(), String::new()),
        Status::Unverified => (
            "warn",
            "模型说做完了，但没能确认。".to_string(),
            join(&model_said("模型说："), "请看一眼窗口，确认是不是真的做好了。"),
        ),
        Status::MaxTurns => (
            "warn",
            "试了很多步还没做完，先停下了。".to_string(),
            "可以把要做的事说得更具体些，或拆成几步再试。".to_string(),
        ),
        Status::Timeout => (
            "warn",
            "超过两分钟还没做完，先停下了。".to_string(),
            "可以把要做的事拆成几步，一次做一步。".to_string(),
        ),
        Status::Stuck => (
            "warn",
            "模型一直在重复同样的操作，先停下了。".to_string(),
            "可以换个说法再试，或者先手动做一步。".to_string(),
        ),
        Status::Stopped if error.to_lowercase().contains("esc twice") => (
            "esc",
            "你连按了两次 Esc，所有操作都已停下。".to_string(),
            "确认要继续使用时，点“继续使用”。".to_string(),
        ),
        Status::Stopped if error.starts_with("interrupted") => (
            "warn",
            "你动了鼠标或键盘，任务先停下了。".to_string(),
            "需要的话可以再开始一次。".to_string(),
        ),
        Status::Stopped => ("warn", "已停止。".to_string(), String::new()),
        Status::Error if !o.failed_model.is_empty() => {
            let said = model_failed(&error, "规划模型");
            ("bad", said.title, said.detail)
        }
        Status::Error => {
            let said = explain(&error);
            ("bad", said.title, said.detail)
        }
    };
    Ending {
        kind,
        title,
        detail,
        question: if o.status == Status::Asked {
            summary.to_string()
        } else {
            String::new()
        },
        raw: error,
    }
}

fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.into(),
        (_, true) => a.into(),
        _ => format!("{a}\n{b}"),
    }
}

/// Keys the agent let go of, in words.
pub fn released(keys: &[String]) -> String {
    if keys.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = keys.iter().map(|k| keys_name(k)).collect();
        format!("已松开：{}", names.join("、"))
    }
}

fn keys_name(k: &str) -> String {
    match k {
        "left" | "mouse" => "鼠标左键".into(),
        "right" => "鼠标右键".into(),
        "middle" => "鼠标中键".into(),
        other => keys(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(status: Status, summary: &str, error: Option<&str>, failed_model: &str) -> Outcome {
        Outcome {
            status,
            summary: summary.into(),
            error: error.map(str::to_string),
            verified: None,
            turns: 1,
            commands: 1,
            failed_model: failed_model.into(),
            after: None,
        }
    }

    #[test]
    fn endings_say_what_happened() {
        let e = ending(&outcome(
            Status::Error,
            "",
            Some("HTTP 401 from api.example.com: Incorrect API key"),
            "m at api.example.com",
        ));
        assert!(e.title.contains("密钥不对"), "{e:?}");
        let e = ending(&outcome(
            Status::Stopped,
            "stopped: the user pressed Esc twice. Ask them first",
            None,
            "",
        ));
        assert_eq!(e.kind, "esc");
        let e = ending(&outcome(Status::Asked, "Which folder?", None, ""));
        assert_eq!((e.kind, e.question.as_str()), ("asked", "Which folder?"));
        let e = ending(&outcome(Status::Error, "", Some(momodive_core::acting::MESSAGE), ""));
        assert!(e.title.contains("另一个 momodive"), "{e:?}");
    }

    #[test]
    fn steps_and_errors_are_in_chinese() {
        assert_eq!(
            step("turn 2 of 6: 1280x800 -> m at h").unwrap().1,
            "第 2 轮（最多 6 轮）：看窗口，想下一步"
        );
        assert_eq!(step("say: 'all set'").unwrap().1, "模型说：all set");
        assert_eq!(step("step_done p=0.93").unwrap().1, "决策模型判断：已完成的把握约 93%");
        assert!(
            step("not done yet: step_done p=0.30 < 0.5, continuing")
                .unwrap()
                .1
                .contains("30%")
        );
        assert!(step("cmd 1.2  press #3").is_none());
        assert_eq!(
            step("  SKIPPED press #3: repeated").unwrap().1,
            "跳过：点按第 3 个元素（重复或不该做）"
        );
        assert_eq!(step("press #3 -> pressed").unwrap().1, "点按第 3 个元素");
        assert_eq!(
            step(r#"set #2 "hello" -> set"#).unwrap().1,
            "把第 2 个元素的内容改成 “hello”"
        );
        assert_eq!(step("press ctrl+s -> sent").unwrap().1, "按键 「Ctrl+S」");
        assert_eq!(step("click 10 20 right -> clicked").unwrap().1, "右键点击位置 (10, 20)");
        assert_eq!(step("scroll 1 2 0 300 failed: no").unwrap().1, "没做成：向下滚动");
        assert_eq!(
            step("decider: done with p=0.93").unwrap().1,
            "决策模型判断：已完成的把握约 93%"
        );
        assert!(step("something new").is_none());
        let e = error("task 4 is running; wait until it ends, or stop it");
        assert!(e.contains("有任务在运行"), "{e}");
        let e = explain("the planner model failed: HTTP 401 from api.example.com: Incorrect API key");
        assert!(e.title.contains("密钥不对"), "{e:?}");
        let e = explain("the planner model failed: api.example.com: the server's name was not found");
        assert!(e.title.contains("连不上") && e.detail.contains("找不到"), "{e:?}");
        for e in [
            "no planner model is set. Set MOMODIVE_PLANNER_BASE_URL",
            "stopped: the user pressed Esc twice. Ask them",
            "real mouse and keyboard input is off. Work in background mode",
            "anything else at all",
        ] {
            let said = explain(e);
            assert!(!said.title.is_ascii() && !said.title.contains("MOMODIVE"), "{said:?}");
        }
    }
}
