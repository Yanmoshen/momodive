// momodive's page. Everything it shows from outside (window titles, model
// names, what a model says) goes in as plain text, never as markup.
"use strict";

(function () {
  // In the app, Tauri gives `invoke`. Opened in a browser for development,
  // the page fills itself with made-up data (demo.js) instead.
  if (window.__TAURI__ && window.__TAURI__.core) {
    start((cmd, args) => window.__TAURI__.core.invoke(cmd, args || {}));
  } else {
    const s = document.createElement("script");
    s.src = "demo.js";
    s.onload = () => start(window.momodiveDemo);
    document.head.appendChild(s);
  }

  function start(call) {
    const $ = (id) => document.getElementById(id);

    /** An element with text and attributes, never markup. */
    function el(tag, props, ...children) {
      const node = document.createElement(tag);
      for (const [k, v] of Object.entries(props || {})) {
        if (v === undefined || v === null || v === false) continue;
        if (k === "text") node.textContent = v;
        else if (k === "class") node.className = v;
        else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
        else if (k in node && typeof v !== "string") node[k] = v;
        else node.setAttribute(k, v === true ? "" : v);
      }
      for (const c of children.flat()) if (c != null) node.append(c);
      return node;
    }

    /** A message box: level good, warn or bad; a title and a line under it. */
    function say(box, level, title, detail) {
      box.replaceChildren();
      box.className = "message" + (level ? " " + level : "");
      if (!title) { box.hidden = true; return; }
      box.append(el("strong", { text: title }));
      if (detail) box.append(el("span", { text: detail }));
      box.hidden = false;
    }

    const errorText = (e) => (typeof e === "string" ? e : "出了点问题，请再试一次。");

    async function busy(button, label, work) {
      const was = button.textContent;
      const icon = button.querySelector("svg");
      button.disabled = true;
      button.classList.add("busy");
      if (label) {
        button.replaceChildren();
        if (icon) button.append(icon);
        button.append(label);
      }
      try {
        return await work();
      } finally {
        button.disabled = false;
        button.classList.remove("busy");
        if (label) {
          button.replaceChildren();
          if (icon) button.append(icon);
          button.append(was.trim());
        }
      }
    }

    // ---------- navigation ----------
    const tabs = Array.from(document.querySelectorAll(".nav-item"));
    let current = "";
    function show(page, focus) {
      current = page;
      for (const t of tabs) {
        const on = t.dataset.page === page;
        t.setAttribute("aria-selected", on ? "true" : "false");
        t.tabIndex = on ? 0 : -1;
        $("page-" + t.dataset.page).hidden = !on;
        if (on && focus) t.focus();
      }
      if (page === "task") refreshTask();
      if (page === "models") loadModels();
      if (page === "connect") loadConnections();
      if (page === "settings") loadSettings();
    }
    for (const t of tabs) {
      t.addEventListener("click", () => show(t.dataset.page));
      t.addEventListener("keydown", (e) => {
        const i = tabs.indexOf(t);
        const go = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
        if (go) {
          e.preventDefault();
          show(tabs[(i + go + tabs.length) % tabs.length].dataset.page, true);
        } else if (e.key === "Home") {
          e.preventDefault(); show(tabs[0].dataset.page, true);
        } else if (e.key === "End") {
          e.preventDefault(); show(tabs[tabs.length - 1].dataset.page, true);
        }
      });
    }
    for (const b of document.querySelectorAll("[data-goto]")) {
      b.addEventListener("click", () => show(b.dataset.goto, true));
    }

    let overview = { ready: false, real_input: false };
    async function loadOverview() {
      try {
        overview = await call("overview");
      } catch (e) {
        overview = { ready: false, real_input: false, problem: errorText(e) };
      }
      $("need-model").hidden = overview.ready;
      const drive = document.querySelector('input[name="mode"][value="drive"]');
      drive.disabled = !overview.real_input;
      $("drive-hint").textContent = overview.real_input
        ? "会接管鼠标和键盘，操作时请别动它们"
        : "要先到左侧“设置”里打开前台模式";
      if (drive.disabled && drive.checked) {
        document.querySelector('input[name="mode"][value="background"]').checked = true;
      }
      return overview;
    }

    // ---------- 任务 ----------
    let task = null;      // the task shown
    let polling = null;
    let stopping = false;

    async function loadWindows() {
      const select = $("window");
      const keep = select.value;
      const hint = $("window-hint");
      try {
        const list = await call("windows");
        select.replaceChildren();
        if (!list.length) {
          select.append(el("option", { value: "", text: "没有可选的窗口" }));
          hint.textContent = "先打开要操作的软件，再点“刷新”。";
        } else {
          select.append(el("option", { value: "", text: "请选择一个窗口…" }));
          for (const w of list) {
            const title = w.title ? w.title : "（无标题）";
            const label = w.app + " — " + title + (w.note ? "（" + w.note + "）" : "");
            select.append(el("option", { value: String(w.id), text: label, disabled: !w.usable }));
          }
          hint.textContent = "共 " + list.length + " 个窗口。被遮住或在别的窗口后面也可以操作。";
          if (keep && list.some((w) => String(w.id) === keep)) select.value = keep;
        }
        select.disabled = false;
        hint.className = "hint";
      } catch (e) {
        select.disabled = true;
        if (task && task.running && !select.value) {
          select.replaceChildren(el("option", { value: "", text: "任务进行中…" }));
        }
        hint.textContent = task && task.running ? "任务运行时不能换窗口。等它结束，或先点“停止”。" : errorText(e);
        hint.className = "hint" + (task && task.running ? "" : " bad");
      }
    }

    function setRunning(running) {
      $("start").disabled = running;
      $("task-text").disabled = running;
      for (const r of document.querySelectorAll('input[name="mode"]')) {
        r.disabled = running || (r.value === "drive" && !overview.real_input);
      }
      if (running) {
        $("window").disabled = true;
        $("window-hint").className = "hint";
        $("window-hint").textContent = "任务运行时不能换窗口。等它结束，或先点“停止”。";
      }
      $("refresh-windows").disabled = running;
    }

    function stepClass(kind) {
      return ["turn", "act", "say", "fail", "skip", "check", "wait"].includes(kind) ? kind : "";
    }

    function renderTask(t) {
      task = t;
      $("progress").hidden = false;
      const pill = $("progress-state");
      $("progress-task").textContent = "“" + t.text + "”" + (t.drive ? "（前台）" : "");
      if (t.running) {
        pill.className = "pill run";
        pill.textContent = stopping ? "正在停止…" : "进行中 · " + t.seconds + " 秒";
      } else {
        const k = t.ending ? t.ending.kind : "";
        pill.className = "pill " + ({ done: "good", bad: "bad" }[k] || "warn");
        pill.textContent = { done: "已完成", asked: "等你回答", esc: "已急停", bad: "出错了" }[k] || "已结束";
      }
      const steps = $("steps");
      const atBottom = steps.scrollHeight - steps.scrollTop - steps.clientHeight < 24;
      steps.replaceChildren(
        ...(t.steps.length
          ? t.steps.map((s) => el("li", { class: stepClass(s.kind), text: s.text }))
          : [el("li", { class: "empty", text: t.running ? "正在看窗口…" : "没有记录到步骤。" })])
      );
      if (atBottom) steps.scrollTop = steps.scrollHeight;

      const end = t.ending;
      $("ending").hidden = !end;
      if (end) {
        $("ending-title").className = "ending-title " + end.kind;
        $("ending-title").textContent = end.title;
        $("ending-detail").textContent = end.detail || "";
        $("ending-detail").hidden = !end.detail;
        $("ask").hidden = end.kind !== "asked";
        $("question").textContent = end.question || "";
        $("esc-box").hidden = end.kind !== "esc";
        $("ending-raw").hidden = !end.raw || end.kind === "done";
        $("ending-raw-text").textContent = end.raw || "";
        if (t.image) {
          $("shot-img").src = t.image;
          $("shot").hidden = false;
        } else {
          $("shot").hidden = true;
        }
      }
      setRunning(t.running);
    }

    function poll() {
      clearTimeout(polling);
      if (!task || !task.running) return;
      polling = setTimeout(async () => {
        try {
          let t = await call("task", { id: task.id, image: false });
          if (!t.running) t = await call("task", { id: task.id, image: true });
          renderTask(t);
          if (!t.running) {
            stopping = false;
            loadWindows();
            if (t.ending && t.ending.kind === "asked") $("answer").focus();
          }
        } catch (e) {
          say($("task-message"), "bad", errorText(e));
        }
        poll();
      }, 700);
    }

    async function refreshTask() {
      await loadOverview();
      if (!task) {
        try {
          const t = await call("last_task");
          if (t) renderTask(t);
        } catch (_) { /* nothing to pick up */ }
      }
      if (task && task.running) {
        setRunning(true);
        poll();
      } else {
        setRunning(false);
        loadWindows();
      }
    }

    async function startTask(text) {
      const msg = $("task-message");
      say(msg);
      const id = Number($("window").value);
      if (!id) { say(msg, "warn", "请先选一个目标窗口。"); $("window").focus(); return; }
      if (!text.trim()) { say(msg, "warn", "请写下要做的事。"); $("task-text").focus(); return; }
      if (!overview.ready) {
        say(msg, "warn", "还没设置规划模型。", "请在左侧点“模型”，填好后再开始。");
        return;
      }
      const drive = document.querySelector('input[name="mode"]:checked').value === "drive";
      await busy($("start"), "正在开始…", async () => {
        try {
          const newId = await call("start_task", { window: id, text, drive });
          stopping = false;
          renderTask({ id: newId, window: id, text, drive, running: true, seconds: 0, steps: [], ending: null });
          poll();
        } catch (e) {
          say(msg, "bad", errorText(e));
        }
      });
      setRunning(task && task.running);
    }

    $("start").addEventListener("click", () => startTask($("task-text").value));
    $("task-text").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); startTask($("task-text").value); }
    });
    $("refresh-windows").addEventListener("click", () => busy($("refresh-windows"), null, loadWindows));

    // Stop: always clickable; it waits for the action at hand to finish.
    $("stop").addEventListener("click", async () => {
      const button = $("stop");
      const label = button.querySelector("span");
      if (stopping) return;
      stopping = true;
      button.disabled = true;
      label.textContent = "正在停止…";
      if (task && task.running) renderTask(task);
      try {
        const released = await call("stop");
        say($("task-message"), "", "已停止。", released || "");
      } catch (e) {
        say($("task-message"), "bad", errorText(e));
      } finally {
        button.disabled = false;
        label.textContent = "停止";
        if (!task || !task.running) stopping = false;
      }
    });

    $("answer-go").addEventListener("click", () => {
      const answer = $("answer").value.trim();
      if (!answer || !task) { $("answer").focus(); return; }
      const text = task.text + "\n\n（你刚才问：" + ($("question").textContent || "") + "\n我的回答：" + answer + "）";
      $("task-text").value = text;
      $("answer").value = "";
      startTask(text);
    });
    $("answer").addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); $("answer-go").click(); }
    });

    $("resume").addEventListener("click", () =>
      busy($("resume"), "请稍候…", async () => {
        try {
          await call("resume");
          $("esc-box").hidden = true;
          say($("task-message"), "good", "可以继续使用了。");
          loadWindows();
        } catch (e) {
          say($("task-message"), "bad", errorText(e));
        }
      })
    );

    // ---------- 模型 ----------
    let models = null;
    const lastTest = {};
    const roleBoxes = {};

    function buildRole(box, role) {
      const id = (n) => role + "-" + n;
      const url = el("input", { type: "url", id: id("url"), autocomplete: "off", spellcheck: "false", placeholder: "例如 https://api.example.com/v1" });
      const key = el("input", { type: "password", id: id("key"), autocomplete: "off", spellcheck: "false" });
      const keyHint = el("p", { class: "hint", id: id("key-hint") });
      const model = el("input", { type: "text", id: id("model"), autocomplete: "off", spellcheck: "false", placeholder: "例如 qwen3-vl-plus" });
      const pick = el("select", { id: id("pick"), hidden: true, "aria-label": "从读取到的模型中选择" });
      const listBtn = el("button", { class: "btn", type: "button", text: "读取模型列表" });
      const testBtn = el("button", { class: "btn", type: "button", text: "测试" });
      const result = el("p", { class: "message", role: "status", "aria-live": "polite", hidden: true });
      const coords = el("select", { id: id("coords") },
        el("option", { value: "auto", text: "自动（推荐）" }),
        el("option", { value: "pixels", text: "按图片像素" }),
        el("option", { value: "norm1000", text: "按 0 到 1000 的比例" }));
      box.append(
        el("div", { class: "grid2" },
          el("div", { class: "field" }, el("label", { for: id("url"), text: "服务地址" }), url),
          el("div", { class: "field" }, el("label", { for: id("key"), text: "密钥" }), key, keyHint)),
        el("div", { class: "field" },
          el("label", { for: id("model"), text: "模型名" }),
          el("div", { class: "model-pick" }, model),
          pick,
          el("p", { class: "hint", id: id("model-hint"), text: "可以点“读取模型列表”从服务上选，读不到就手动填写。" })),
        el("div", { class: "actions" }, listBtn, testBtn),
        result,
        el("details", { class: "more" },
          el("summary", { text: "更多" }),
          el("div", { class: "field" },
            el("label", { for: id("coords"), text: "坐标方式" }), coords,
            el("p", { class: "hint", text: "模型说出点击位置的方式。一般保持“自动”，会按模型名选；点偏了再换另一种试试。" }))));

      const form = () => ({ base_url: url.value.trim(), model: model.value.trim(), api_key: key.value, coordinates: coords.value });
      const updateKeyHint = () => {
        const saved = models && models[role];
        const savedKey = saved && saved.key !== "none";
        const moved = savedKey && hostOf(url.value) !== hostOf(saved.base_url);
        if (key.value) {
          keyHint.textContent = "保存后替换原来的密钥。";
          keyHint.className = "hint";
        } else if (moved) {
          keyHint.textContent = "服务地址换了，为了安全请重新填写密钥。";
          keyHint.className = "hint bad";
        } else if (savedKey) {
          keyHint.textContent = saved.key === "env" ? "用的是这台电脑环境变量里的密钥。留空表示不改。" : "留空表示不改；要换密钥就填新的。";
          keyHint.className = "hint";
        } else {
          keyHint.textContent = "本机上的服务（如 Ollama）不需要密钥，可以留空。";
          keyHint.className = "hint";
        }
        key.placeholder = savedKey && !moved ? "已保存" : "";
      };
      url.addEventListener("input", () => { updateKeyHint(); lastTest[role] = null; });
      key.addEventListener("input", () => { updateKeyHint(); lastTest[role] = null; });
      model.addEventListener("input", () => { lastTest[role] = null; });
      pick.addEventListener("change", () => { if (pick.value) { model.value = pick.value; lastTest[role] = null; } });

      listBtn.addEventListener("click", () =>
        busy(listBtn, "正在读取…", async () => {
          say(result);
          try {
            const names = await call("list_models", { which: role, form: form() });
            pick.replaceChildren(el("option", { value: "", text: "从 " + names.length + " 个模型中选择…" }),
              ...names.map((n) => el("option", { value: n, text: n })));
            pick.hidden = names.length === 0;
            if (names.length) {
              if (names.includes(model.value)) pick.value = model.value;
              pick.focus();
            } else {
              say(result, "warn", "服务上没有列出模型。", "请手动填写模型名。");
            }
          } catch (e) {
            pick.hidden = true;
            say(result, "bad", errorText(e));
          }
        }));

      testBtn.addEventListener("click", () =>
        busy(testBtn, "正在测试…", async () => {
          say(result);
          try {
            const r = await call("test_model", { which: role, form: form() });
            lastTest[role] = r.level;
            say(result, r.level, r.title, r.detail);
          } catch (e) {
            lastTest[role] = "bad";
            say(result, "bad", errorText(e));
          }
        }));

      roleBoxes[role] = { url, key, model, pick, coords, result, form, updateKeyHint };
    }

    function hostOf(u) {
      const m = /^\s*(https?):\/\/([^/?#]*)/i.exec(u || "");
      if (!m) return "";
      let host = m[2].toLowerCase();
      if (!/:\d+$/.test(host) && !host.endsWith("]")) host += m[1].toLowerCase() === "https" ? ":443" : ":80";
      return m[1].toLowerCase() + "://" + host;
    }

    buildRole(document.querySelector('.role[data-role="planner"]'), "planner");
    buildRole(document.querySelector('.role[data-role="decider"]'), "decider");

    function deciderMode() {
      const r = document.querySelector('input[name="decider-mode"]:checked');
      return r ? r.value : "none";
    }
    for (const r of document.querySelectorAll('input[name="decider-mode"]')) {
      r.addEventListener("change", () => {
        document.querySelector('.role[data-role="decider"]').hidden = deciderMode() !== "own";
      });
    }

    function fillModels(view) {
      models = view;
      for (const role of ["planner", "decider"]) {
        const b = roleBoxes[role];
        const v = view[role];
        b.url.value = v.base_url;
        b.model.value = v.model;
        b.key.value = "";
        b.coords.value = v.coordinates;
        b.pick.hidden = true;
        b.updateKeyHint();
      }
      for (const r of document.querySelectorAll('input[name="decider-mode"]')) r.checked = r.value === view.decider_mode;
      document.querySelector('.role[data-role="decider"]').hidden = view.decider_mode !== "own";
      const problem = $("models-problem");
      problem.hidden = !view.problem;
      problem.querySelector("p").textContent = view.problem || "";
      const envNote = $("models-env");
      envNote.hidden = !view.env_note;
      envNote.querySelector("p").textContent = view.env_note || "";
      $("models-path").textContent = "设置保存在：" + view.path + (view.portable ? "（便携模式：和程序放在同一个文件夹）" : "");
    }

    async function loadModels() {
      try {
        fillModels(await call("load_models"));
      } catch (e) {
        say($("models-message"), "bad", errorText(e));
      }
    }

    $("save-models").addEventListener("click", () =>
      busy($("save-models"), "正在保存…", async () => {
        const msg = $("models-message");
        say(msg);
        const mode = deciderMode();
        try {
          const view = await call("save_models", {
            form: { planner: roleBoxes.planner.form(), decider_mode: mode, decider: roleBoxes.decider.form() },
          });
          const failed = ["planner"].concat(mode === "own" ? ["decider"] : [])
            .filter((r) => lastTest[r] === "bad");
          const untested = ["planner"].concat(mode === "own" ? ["decider"] : [])
            .filter((r) => !lastTest[r]);
          fillModels(view);
          if (failed.length) {
            say(msg, "warn", "已保存，但刚才的测试没有通过。", "这样设置的话，任务很可能会失败。建议按测试结果的提示改好后再保存。");
          } else if (untested.length) {
            say(msg, "good", "已保存。", "建议点“测试”确认一下能用。");
          } else {
            say(msg, "good", "已保存。", "下次开始任务时就会用新的设置，不用重启。");
          }
          loadOverview();
        } catch (e) {
          say(msg, "bad", "没有保存。", errorText(e));
        }
      }));

    // ---------- 连接 ----------
    function connCard(c) {
      const state = !c.installed ? ["没安装", ""] : c.connected ? ["已接上", "good"] : ["未接上", ""];
      const card = el("div", { class: "card conn" },
        el("div", { class: "conn-head" },
          el("h2", { text: c.name }),
          el("span", { class: "pill " + state[1], text: state[0] })),
        el("p", { class: "desc", text: c.note }));
      if (c.installed) {
        const actions = el("div", { class: "actions" });
        const add = (text, on, cls) => {
          const b = el("button", { class: "btn " + (cls || ""), type: "button", text });
          b.addEventListener("click", () =>
            busy(b, on ? "正在接上…" : "正在断开…", async () => {
              const msg = $("conn-message");
              say(msg);
              try {
                const v = await call("set_connection", { client: c.id, on });
                card.replaceWith(connCard(v));
                say(msg, "good", on ? c.name + " 已接上 momodive。" : c.name + " 已断开 momodive。", "请重新打开 " + c.name + " 让改动生效。");
              } catch (e) {
                say(msg, "bad", errorText(e));
              }
            }));
          actions.append(b);
        };
        if (!c.connected) add("接上", true, "accent");
        else {
          if (c.elsewhere) add("改接到这里", true, "accent");
          add("断开", false, "");
        }
        card.append(actions);
      }
      return card;
    }

    async function loadConnections() {
      const list = $("conn-list");
      if (!list.children.length) {
        list.append(
          el("div", { class: "card conn" }, el("h2", { text: "Codex" }), el("p", { class: "desc", text: "正在检查…" })),
          el("div", { class: "card conn" }, el("h2", { text: "Claude Code" }), el("p", { class: "desc", text: "正在检查…" })));
      }
      try {
        const views = await call("connections");
        list.replaceChildren(...views.map(connCard));
      } catch (e) {
        say($("conn-message"), "bad", errorText(e));
      }
    }
    $("refresh-conn").addEventListener("click", () => busy($("refresh-conn"), null, loadConnections));

    // ---------- 设置 ----------
    async function loadSettings() {
      const o = await loadOverview();
      $("real-input").setAttribute("aria-checked", o.real_input ? "true" : "false");
      $("about").textContent = "momodive 桌面版 " + (o.version || "") + "。开源软件，可以搭配任意兼容 OpenAI 格式的模型使用。";
      $("about-path").textContent = o.path ? "设置文件：" + o.path + (o.portable ? "（便携模式）" : "") : "";
    }

    async function setRealInput(on) {
      const sw = $("real-input");
      sw.disabled = true;
      try {
        const now = await call("set_real_input", { on });
        sw.setAttribute("aria-checked", now ? "true" : "false");
        say($("settings-message"), now ? "warn" : "good",
          now ? "前台模式已打开。" : "前台模式已关闭。",
          now ? "开始任务时可以选择“前台”。连按两次 Esc 可以随时全部停止。" : "momodive 只会在后台操作目标窗口。");
        loadOverview();
      } catch (e) {
        say($("settings-message"), "bad", errorText(e));
      } finally {
        sw.disabled = false;
      }
    }

    const dialog = $("confirm");
    $("real-input").addEventListener("click", () => {
      if ($("real-input").getAttribute("aria-checked") === "true") {
        setRealInput(false);
      } else {
        dialog.showModal();
        $("confirm-no").focus();
      }
    });
    $("confirm-no").addEventListener("click", () => dialog.close());
    $("confirm-yes").addEventListener("click", () => { dialog.close(); setRealInput(true); });
    dialog.addEventListener("close", () => $("real-input").focus());

    // ---------- start ----------
    const params = new URLSearchParams(location.search);
    const first = params.get("page");
    show(tabs.some((t) => t.dataset.page === first) ? first : "task");
  }
})();
