//! On the real desktop, background mode only, against a window this test
//! makes itself: a small Win32 window with a Name field, a Password field
//! holding a known secret, a button and a check box, shown without
//! activation at the bottom of the z-order. Nothing here uses real input:
//! real_input stays off, the pointer and keyboard are never driven, and no
//! other window is touched or recorded. Each test closes its window, stops
//! the engine (which lets go of everything and removes the hooks) and ends
//! within seconds.
//!
//! The settings come from an empty file in the temp folder, never the
//! user's own. Set `MOMODIVE_CHECK_SHOTS` to a folder to keep the frames.
//!
//! Run them on purpose only:
//! `cargo build -p momodive && cargo test -p momodive-windows --test check_real_window -- --ignored --test-threads=1`
#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use momodive_core::engine::Observation;
use momodive_core::{ActReport, AxElement, Mode, Service};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD, GetCursorPos, GetDlgItem, GetForegroundWindow, GetMessageW,
    GetWindowTextW, HMENU, HWND_BOTTOM, IDC_ARROW, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW, SetWindowPos, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

const NAME_ID: i32 = 1;
const PASSWORD_ID: i32 = 2;
const BUTTON_ID: i32 = 3;
const CHECK_ID: i32 = 4;
const SECRET: &str = "check-secret-5b1e";

static CLICKS: AtomicU32 = AtomicU32::new(0);

/// One real window at a time, and one input monitor per process.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static SETTINGS: Once = Once::new();
    SETTINGS.call_once(|| {
        let dir = std::env::temp_dir().join(format!("momodive-check-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, "{}").unwrap();
        // SAFETY: set once, before any thread of these tests reads it.
        unsafe {
            std::env::set_var("MOMODIVE_CONFIG", &file);
            std::env::set_var("MOMODIVE_REAL_INPUT", "0");
            std::env::set_var("MOMODIVE_PLANNER_BASE_URL", "http://127.0.0.1:9/v1");
            std::env::set_var("MOMODIVE_PLANNER_MODEL", "fake");
            std::env::remove_var("MOMODIVE_PLANNER_API_KEY");
        }
    });
    guard
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if (wparam.0 & 0xFFFF) as i32 == BUTTON_ID && ((wparam.0 >> 16) & 0xFFFF) as u32 == BN_CLICKED => {
            CLICKS.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: our own window, on its own thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The test's own window, on a thread with its message loop. Dropping it
/// closes the window.
struct Fixture {
    hwnd: isize,
    title: String,
    thread: Option<JoinHandle<()>>,
}

fn child(parent: HWND, class: PCWSTR, title: &str, style: u32, id: i32, r: [i32; 4]) {
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a child of our own window; the title outlives the call.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            r[0],
            r[1],
            r[2],
            r[3],
            Some(parent),
            Some(HMENU(id as isize as *mut _)),
            None,
            None,
        )
        .expect("child window");
    }
}

impl Fixture {
    fn open() -> Fixture {
        CLICKS.store(0, Ordering::SeqCst);
        let title = format!("momodive check window {}", std::process::id());
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (made, shown) = channel();
        let (out, name) = (hwnd.clone(), title.clone());
        let thread = std::thread::spawn(move || {
            // Per-monitor DPI awareness before any window, as the engine has it.
            let _ = momodive_windows::win::init();
            // SAFETY: a plain Win32 window on this thread with its message loop.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap();
                let class = w!("MomodiveCheckWindow");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: instance.into(),
                    lpszClassName: class,
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                    hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
                    ..Default::default()
                });
                let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_APPWINDOW,
                    class,
                    PCWSTR(wide.as_ptr()),
                    WS_CAPTION | WS_SYSMENU | WS_BORDER,
                    80,
                    80,
                    460,
                    260,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
                .expect("test window");
                child(hwnd, w!("STATIC"), "Name", 0, 100, [12, 16, 80, 20]);
                let edit = (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32;
                child(hwnd, w!("EDIT"), "", edit, NAME_ID, [100, 12, 300, 26]);
                child(hwnd, w!("STATIC"), "Password", 0, 101, [12, 56, 80, 20]);
                let password = edit | ES_PASSWORD as u32;
                child(hwnd, w!("EDIT"), SECRET, password, PASSWORD_ID, [100, 52, 300, 26]);
                let button = WS_TABSTOP.0 | BS_PUSHBUTTON as u32;
                child(hwnd, w!("BUTTON"), "Press me", button, BUTTON_ID, [100, 100, 140, 34]);
                let check = WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
                child(hwnd, w!("BUTTON"), "Agree", check, CHECK_ID, [100, 150, 140, 26]);
                // Shown at the bottom of the z-order, never activated: the
                // user's own windows stay where they are.
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                out.store(hwnd.0 as isize, Ordering::SeqCst);
                let _ = made.send(());
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        shown
            .recv_timeout(Duration::from_secs(5))
            .expect("the test window opens");
        std::thread::sleep(Duration::from_millis(300));
        Fixture {
            hwnd: hwnd.load(Ordering::SeqCst),
            title,
            thread: Some(thread),
        }
    }

    fn h(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn text(&self, id: i32) -> String {
        // SAFETY: a child of our own window; the buffer outlives the call.
        unsafe {
            let Ok(c) = GetDlgItem(Some(self.h()), id) else {
                return String::new();
            };
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(c, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    fn checked(&self) -> bool {
        // SAFETY: our own check box.
        unsafe {
            let c = GetDlgItem(Some(self.h()), CHECK_ID).unwrap();
            SendMessageW(c, BM_GETCHECK, None, None).0 == 1
        }
    }

    fn in_front(&self) -> bool {
        // SAFETY: reads which window is in front; nothing changes.
        unsafe { GetForegroundWindow() == self.h() }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: asks our own window to close; its thread ends with it.
        unsafe {
            let _ = PostMessageW(Some(self.h()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The real service, stopped however the test ends.
struct Real(Service);

impl Drop for Real {
    fn drop(&mut self) {
        self.0.shut_down();
    }
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: reads the pointer position only.
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn keep(name: &str, jpeg: &[u8]) {
    if let Some(dir) = std::env::var_os("MOMODIVE_CHECK_SHOTS") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), jpeg);
    }
}

fn find<'a>(o: &'a Observation, role: &str, name: &str) -> &'a AxElement {
    o.elements
        .iter()
        .find(|e| e.role == role && e.name() == name)
        .unwrap_or_else(|| {
            panic!(
                "no {role} {name:?} in {:?}",
                o.element_lines(momodive_core::model::Space::Pixels).0
            )
        })
}

fn centre(e: &AxElement) -> (i64, i64) {
    (e.x + e.w / 2, e.y + e.h / 2)
}

fn act(s: &Service, o: &Observation, lines: &[&str]) -> ActReport {
    let lines = lines.iter().map(|l| l.to_string()).collect();
    s.act(o.id, lines, Some(Mode::Background), &Arc::new(AtomicBool::new(false)))
        .expect("the batch starts")
}

fn outcomes(r: &ActReport) -> Vec<String> {
    r.results
        .iter()
        .map(|l| match &l.outcome {
            Ok(how) => format!("ok: {} -> {how}", l.line),
            Err(why) => format!("failed: {} -> {why}", l.line),
        })
        .collect()
}

/// Our window's id, and only ours: other windows are not looked at.
fn our_window(s: &Service, f: &Fixture) -> i64 {
    let id = s
        .windows()
        .unwrap()
        .into_iter()
        .find(|w| w.title == f.title)
        .map(|w| w.id)
        .expect("the test window is listed");
    assert_eq!(id as isize, f.hwnd);
    id
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn observe_reads_the_controls_never_the_password_and_captures_the_window() {
    let _one = serial();
    let f = Fixture::open();
    let s = Real(momodive_windows::win::service());
    let id = our_window(&s.0, &f);
    let o = s.0.observe(id).unwrap();
    keep("observe.jpg", &o.jpeg);
    eprintln!(
        "{}x{}, {:?}",
        o.width,
        o.height,
        o.element_lines(momodive_core::model::Space::Pixels).0
    );
    assert!(o.width > 100 && o.height > 100, "{}x{}", o.width, o.height);
    assert_eq!(&o.jpeg[..2], &[0xFF, 0xD8], "a JPEG");
    find(&o, "button", "Press me");
    find(&o, "checkbox", "Agree");
    assert_eq!(o.password_fields, 1, "the password field is seen and left out");
    let listed = format!("{:?} {}", o.elements, o.state_text());
    assert!(!listed.contains(SECRET), "the password was read");
    assert!(!f.in_front());
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn element_lines_fill_press_and_check_in_the_background() {
    let _one = serial();
    let f = Fixture::open();
    let s = Real(momodive_windows::win::service());
    let (id, pointer) = (our_window(&s.0, &f), cursor());
    let o = s.0.observe(id).unwrap();
    let field = o.elements.iter().find(|e| e.role == "field").expect("the Name field");
    let (n_field, n_button, n_check) = (
        field.n,
        find(&o, "button", "Press me").n,
        find(&o, "checkbox", "Agree").n,
    );
    let r = act(
        &s.0,
        &o,
        &[
            &format!("set #{n_field} \"Ada\""),
            &format!("type #{n_field} \" Lovelace\""),
            &format!("press #{n_button}"),
            &format!("press #{n_check}"),
        ],
    );
    eprintln!("{:#?}", outcomes(&r));
    assert!(r.ok(), "{:#?}", outcomes(&r));
    assert_eq!(f.text(NAME_ID), "Ada Lovelace");
    assert_eq!(CLICKS.load(Ordering::SeqCst), 1);
    assert!(f.checked());
    assert_eq!(f.text(PASSWORD_ID), SECRET);
    keep("elements.jpg", &r.after.as_ref().unwrap().jpeg);
    assert!(!f.in_front(), "background work brought the window to the front");
    if cursor() != pointer {
        eprintln!("note: the pointer moved during the test (the user may have moved it)");
    }
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn raw_lines_click_and_type_by_posted_messages() {
    let _one = serial();
    let f = Fixture::open();
    let s = Real(momodive_windows::win::service());
    let id = our_window(&s.0, &f);
    let o = s.0.observe(id).unwrap();
    let (bx, by) = centre(find(&o, "button", "Press me"));
    let field = o.elements.iter().find(|e| e.role == "field").unwrap();
    let (fx, fy) = centre(field);
    let r = act(
        &s.0,
        &o,
        &[&format!("click {bx} {by}"), &format!("click {fx} {fy}"), "type \"xyz\""],
    );
    eprintln!("{:#?}", outcomes(&r));
    assert_eq!(CLICKS.load(Ordering::SeqCst), 1, "{:#?}", outcomes(&r));
    assert!(r.ok(), "{:#?}", outcomes(&r));
    assert_eq!(f.text(NAME_ID), "xyz");
    assert!(!f.in_front());
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn the_password_field_is_not_filled() {
    let _one = serial();
    let f = Fixture::open();
    let s = Real(momodive_windows::win::service());
    let id = our_window(&s.0, &f);
    let o = s.0.observe(id).unwrap();
    // The password field sits under the Name field: 40 px lower.
    let field = o.elements.iter().find(|e| e.role == "field").unwrap();
    let (px, py) = centre(field);
    let py = py + (40.0 * f64::from(o.height) / 260.0) as i64;
    let r = act(&s.0, &o, &[&format!("click {px} {py}"), "type \"x\""]);
    eprintln!("{:#?}", outcomes(&r));
    // Freefall's gate asks before typing into a password field, and with
    // nobody to ask that is a no. Fails while Service runs without the gate.
    assert_eq!(f.text(PASSWORD_ID), SECRET, "bug: the password field was typed into");
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn a_stop_ends_running_lines_and_nothing_after_runs() {
    let _one = serial();
    let f = Fixture::open();
    let s = Real(momodive_windows::win::service());
    let id = our_window(&s.0, &f);
    let o = s.0.observe(id).unwrap();
    let n = find(&o, "button", "Press me").n;
    let (service, oid) = (s.0.clone(), o.id);
    let acting = std::thread::spawn(move || {
        let start = Instant::now();
        let lines = vec!["wait 4000".to_string(), format!("press #{n}")];
        let r = service.act(oid, lines, Some(Mode::Background), &Arc::new(AtomicBool::new(false)));
        (r.map(|r| outcomes(&r)), start.elapsed())
    });
    std::thread::sleep(Duration::from_millis(300));
    let released = s.0.stop().unwrap();
    let (r, took) = acting.join().unwrap();
    eprintln!("{r:?} in {took:?}, released {released:?}");
    // The lines stop at once; the call still waits for the window to settle
    // (up to engine::SETTLE_MAX) before it answers.
    assert!(took < Duration::from_secs(3), "took {took:?}");
    assert!(r.unwrap()[0].contains("stopped"));
    assert_eq!(CLICKS.load(Ordering::SeqCst), 0);
}

// ------------------------------------------------------------------- MCP

/// A JSON string literal.
fn js(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Every string value after `"key":` in a line of JSON, unescaped. Enough
/// for the server's answers; the windows crate has no JSON parser.
fn strings_of(line: &str, key: &str) -> Vec<String> {
    let mark = format!("\"{key}\":\"");
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find(&mark) {
        let mut chars = rest[i + mark.len()..].char_indices();
        let mut s = String::new();
        let mut end = rest.len() - i - mark.len();
        while let Some((j, c)) = chars.next() {
            match c {
                '"' => {
                    end = j + 1;
                    break;
                }
                '\\' => match chars.next().map(|(_, e)| e) {
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('u') => {
                        let hex: String = (0..4).filter_map(|_| chars.next().map(|(_, h)| h)).collect();
                        s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some(other) => s.push(other),
                    None => {}
                },
                c => s.push(c),
            }
        }
        found.push(s);
        rest = &rest[i + mark.len() + end..];
    }
    found
}

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    out: Receiver<String>,
    next: u64,
}

impl Mcp {
    fn start() -> Option<Mcp> {
        // target/<profile>/deps/check_real_window-*.exe -> target/<profile>/momodive.exe
        let exe = std::env::current_exe().ok()?.parent()?.parent()?.join("momodive.exe");
        if !exe.exists() {
            eprintln!("skipped: build the server first (cargo build -p momodive)");
            return None;
        }
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, out) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        let mut m = Mcp {
            child,
            stdin,
            out,
            next: 0,
        };
        let init = m.call(
            "initialize",
            r#"{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"check","version":"0"}}"#,
        );
        assert!(init.contains("\"result\""), "{init}");
        m.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        Some(m)
    }

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// The whole answer line.
    fn call(&mut self, method: &str, params: &str) -> String {
        self.next += 1;
        let id = self.next;
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":{},"params":{params}}}"#,
            js(method)
        ));
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let line = self
                .out
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("an answer");
            if line.contains(&format!("\"id\":{id},")) || line.ends_with(&format!("\"id\":{id}}}")) {
                return line;
            }
        }
    }

    /// The tool's text parts, and whether it was an error.
    fn tool(&mut self, name: &str, args: &str) -> (String, bool) {
        let line = self.call("tools/call", &format!(r#"{{"name":{},"arguments":{args}}}"#, js(name)));
        (strings_of(&line, "text").join("\n"), line.contains("\"isError\":true"))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "real window: 只在主人同意时运行"]
fn the_mcp_server_works_the_test_window_over_stdio() {
    let _one = serial();
    let f = Fixture::open();
    let Some(mut m) = Mcp::start() else { return };
    let tools = m.call("tools/list", "{}");
    let names = strings_of(&tools, "name");
    eprintln!("tools: {names:?}");
    for t in ["list_windows", "observe", "act", "stop", "set_mode"] {
        assert!(names.iter().any(|n| n == t), "{t} missing");
    }
    // Only our own line is kept from the list.
    let (list, err) = m.tool("list_windows", "{}");
    assert!(!err);
    let ours = list
        .lines()
        .find(|l| l.contains(&f.title))
        .expect("the test window is listed")
        .to_string();
    drop(list);
    let id: i64 = ours.split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(id as isize, f.hwnd);

    let (mode, err) = m.tool("set_mode", r#"{"mode":"drive"}"#);
    assert!(err && mode.contains("real_input"), "drive must be refused: {mode}");

    let (seen, err) = m.tool("observe", &format!(r#"{{"window":{id}}}"#));
    assert!(!err, "{seen}");
    assert!(!seen.contains(SECRET));
    let n = |role: &str, name: &str| -> u32 {
        let line = seen
            .lines()
            .find(|l| l.contains(role) && l.contains(name))
            .unwrap_or_else(|| panic!("{role} {name} not in {seen}"));
        line.trim_start_matches('#')
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    let (button, check) = (n("button", "\"Press me\""), n("checkbox", "\"Agree\""));
    let (done, err) = m.tool(
        "act",
        &format!(
            r#"{{"lines":[{},{}]}}"#,
            js(&format!("press #{button}")),
            js(&format!("press #{check}"))
        ),
    );
    eprintln!("{}", done.lines().take(3).collect::<Vec<_>>().join(" | "));
    assert!(!err && done.starts_with("ok:"), "{done}");
    assert_eq!(CLICKS.load(Ordering::SeqCst), 1);
    assert!(f.checked());
    let (stopped, err) = m.tool("stop", "{}");
    assert!(!err && stopped.starts_with("stopped"), "{stopped}");
    assert!(!f.in_front());
}
