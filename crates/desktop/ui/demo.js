// Made-up data, for looking at the page in a browser while developing it.
// The app never loads this file: it has Tauri, and asks the real program.
//
//   index.html?page=task&theme=dark&state=running&models=empty
//   state: idle | running | done | asked | esc | error
"use strict";

(function () {
  const q = new URLSearchParams(location.search);
  if (q.get("theme")) document.documentElement.dataset.theme = q.get("theme");
  const state = q.get("state") || "idle";
  const empty = q.get("models") === "empty";
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));

  // A small picture of a window, drawn here so no file is needed.
  function shot() {
    const c = document.createElement("canvas");
    c.width = 480; c.height = 300;
    const g = c.getContext("2d");
    g.fillStyle = "#ffffff"; g.fillRect(0, 0, 480, 300);
    g.fillStyle = "#f0f0f0"; g.fillRect(0, 0, 480, 32);
    g.fillStyle = "#333"; g.font = "14px Segoe UI, sans-serif";
    g.fillText("会议记录.txt - 记事本", 12, 21);
    g.fillStyle = "#222"; g.font = "15px Microsoft YaHei UI, sans-serif";
    g.fillText("明天上午十点开会", 14, 64);
    return c.toDataURL("image/jpeg", 0.8);
  }

  const steps = [
    { kind: "turn", text: "第 1 轮（最多 6 轮）：看窗口，想下一步" },
    { kind: "act", text: "点按第 4 个元素" },
    { kind: "act", text: "在第 7 个元素里输入 “明天上午十点开会”" },
    { kind: "turn", text: "第 2 轮（最多 6 轮）：看窗口，想下一步" },
    { kind: "act", text: "按键 「Ctrl+S」" },
    { kind: "check", text: "决策模型判断：已完成的把握约 94%" },
  ];
  const endings = {
    done: { kind: "done", title: "完成了。", detail: "模型说：已在记事本里写好并保存。\n决策模型认为已完成的把握约 94%。", question: "", raw: "" },
    asked: { kind: "asked", title: "模型有问题要问你。", detail: "", question: "要保存到哪个文件夹？桌面还是“文档”？", raw: "" },
    esc: { kind: "esc", title: "你连按了两次 Esc，所有操作都已停下。", detail: "确认要继续使用时，点“继续使用”。", question: "", raw: "stopped: the user pressed Esc twice" },
    error: { kind: "bad", title: "规划模型出错了：密钥不对。", detail: "服务拒绝了这个密钥，或这个密钥没有使用权限。请到服务商网站重新复制密钥，填好后再试。", question: "", raw: "the planner model failed: HTTP 401 from api.example.com: Incorrect API key provided" },
  };

  let task = null;
  if (state !== "idle") {
    task = {
      id: 3, window: 1002, text: "在记事本里输入“明天上午十点开会”，然后保存", drive: false,
      running: state === "running", seconds: 14,
      steps: state === "running" ? steps.slice(0, 3) : steps,
      ending: endings[state] || null,
      image: state === "running" ? null : shot(),
    };
  }

  let realInput = false;
  const view = {
    planner: empty
      ? { base_url: "", model: "", key: "none", coordinates: "auto" }
      : { base_url: "https://api.example.com/v1", model: "qwen3-vl-plus", key: "saved", coordinates: "auto" },
    decider_mode: empty ? "none" : "same",
    decider: { base_url: "", model: "", key: "none", coordinates: "auto" },
    env_note: null,
    problem: null,
    path: "C:\\Users\\用户\\AppData\\Roaming\\momodive\\config.json",
    portable: false,
  };
  const conns = [
    { id: "codex", name: "Codex", installed: true, connected: true, elsewhere: false, note: "已接上。在里面可以直接让它操作 Windows 窗口。" },
    { id: "claude", name: "Claude Code", installed: true, connected: false, elsewhere: false, note: "还没接上。" },
  ];

  // For pictures: open a part of the page that needs a click.
  window.addEventListener("load", () => setTimeout(() => {
    if (q.get("open") === "confirm") document.getElementById("real-input").click();
    if (q.get("open") === "test") {
      document.querySelector('input[name="decider-mode"][value="own"]').click();
      document.querySelector('#planner-card .actions .btn:last-child').click();
    }
    if (q.get("open") === "more") document.querySelector("#planner-card details").open = true;
  }, 600));

  window.momodiveDemo = async function (cmd, args) {
    await wait(150);
    switch (cmd) {
      case "overview":
        return { ready: !empty, real_input: realInput, problem: null, path: view.path, portable: false, version: "0.1.0" };
      case "windows":
        if (task && task.running) throw "现在有任务在运行。等它结束，或先点“停止”。";
        return [
          { id: 1002, app: "notepad", title: "会议记录.txt - 记事本", note: "", usable: true },
          { id: 1003, app: "msedge", title: "新标签页 - 个人 - Microsoft Edge", note: "", usable: true },
          { id: 1004, app: "explorer", title: "下载", note: "已最小化", usable: true },
          { id: 1005, app: "WindowsTerminal", title: "Windows PowerShell", note: "运行 AI 的窗口，不能操作", usable: false },
        ];
      case "last_task":
      case "task":
        return task;
      case "start_task":
        task = { id: 4, window: args.window, text: args.text, drive: args.drive, running: true, seconds: 0, steps: [], ending: null, image: null };
        return 4;
      case "stop":
        await wait(600);
        if (task) { task.running = false; task.ending = { kind: "warn", title: "已停止。", detail: "", question: "", raw: "" }; }
        return "";
      case "resume":
        return null;
      case "load_models":
        return view;
      case "save_models":
        await wait(300);
        return view;
      case "list_models":
        await wait(500);
        return ["gemini-3.1-flash-lite", "gpt-5.4-mini", "qwen3-vl-plus", "qwen3-vl-flash"];
      case "test_model":
        await wait(700);
        return { level: "good", title: "能用。", detail: "模型正确认出了测试图片的颜色，可以看图。", raw: "" };
      case "set_real_input":
        realInput = args.on;
        return realInput;
      case "connections":
        await wait(400);
        return conns;
      case "set_connection":
        await wait(600);
        return Object.assign({}, conns.find((c) => c.id === args.client), { connected: args.on, note: args.on ? "已接上。" : "还没接上。" });
      default:
        throw "不认识的操作。";
    }
  };
})();
