//! Input. Background mode: window messages posted to the target's own windows
//! only (the one under the point, or the focused one), even while other
//! windows cover them; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window; what the agent holds is tracked and released
//! (`keys::drive`, `Input::release_all`).

use std::time::{Duration, Instant};

use momodive_core::backend::Input;
use momodive_core::plan::{Held, PlannedEvent};
use momodive_core::privacy::{self, Target};
use momodive_core::types::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx, GCL_STYLE,
    GUITHREADINFO, GetClassLongPtrW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    GetWindowThreadProcessId, IsIconic, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_RESTORE, SetForegroundWindow, ShowWindowAsync, WindowFromPoint,
};

use super::probe;
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

const ACTIVATE_WAIT: Duration = Duration::from_millis(300);

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    held: Held,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The target's windows on screen now, topmost first.
fn own_windows(target: Target) -> Vec<(i64, [f64; 4])> {
    privacy::scope(target, &probe::windows())
        .into_iter()
        .filter(|w| w.on_screen)
        .map(|w| (w.id, w.rect))
        .collect()
}

/// The window is one of the target's, or inside one of them.
fn in_target(h: HWND, own: &[(i64, [f64; 4])]) -> bool {
    let root = probe::root_of(h.0 as i64);
    root != 0 && own.iter().any(|(id, _)| *id == root)
}

fn point(x: f64, y: f64) -> POINT {
    POINT {
        x: x.floor() as i32,
        y: y.floor() as i32,
    }
}

/// The target's control at a screen point, whatever covers it: the topmost
/// of the target's windows there, then down through its child windows.
/// (WindowFromPoint would find the window the user has on top.)
fn window_at(own: &[(i64, [f64; 4])], x: f64, y: f64) -> Result<HWND, String> {
    let (top, _) = own
        .iter()
        .find(|(_, [l, t, w, h])| x >= *l && y >= *t && x < l + w && y < t + h)
        .ok_or("off_target_window: the point is not on the target's window")?;
    let mut at = probe::hwnd(*top as isize);
    // Deep enough for any real app; a stale handle ends it sooner.
    for _ in 0..64 {
        let mut client = point(x, y);
        // SAFETY: plain queries on a window of the target; stale handles fail.
        let child = unsafe {
            let _ = ScreenToClient(at, &mut client);
            ChildWindowFromPointEx(at, client, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT)
        };
        if child.0.is_null() || child == at {
            break;
        }
        at = child;
    }
    if !in_target(at, own) {
        return Err("off_target_window".into());
    }
    Ok(at)
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. It must belong to the target.
fn focus_window(own: &[(i64, [f64; 4])]) -> Result<HWND, String> {
    let (top, _) = own.first().ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let top = probe::hwnd(probe::owner_of(probe::hwnd(*top as isize)).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let candidates = if GetGUIThreadInfo(thread, &mut gui).is_ok() {
            // Another window of the same thread may have the focus.
            [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| if in_target(h, own) { h.0 as isize } else { 0 })
        } else {
            [0; 3]
        };
        Ok(probe::hwnd(winlist::first_window(&candidates, top.0 as isize)))
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

/// The message for the second press of a double click, when the window's
/// class asks for one.
fn double_click(h: HWND, msg: u32) -> u32 {
    // SAFETY: a plain query.
    let style = unsafe { GetClassLongPtrW(h, GCL_STYLE) } as u32;
    // WM_xBUTTONDBLCLK comes two after WM_xBUTTONDOWN for every button.
    if style & CS_DBLCLKS.0 != 0 { msg + 2 } else { msg }
}

fn background(events: &[PlannedEvent], target: Target) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let own = own_windows(target);
    let mut focus: Option<HWND> = None;
    // A window that got a press gets everything up to the release, as if it
    // had the mouse captured.
    let mut captured: Option<HWND> = None;
    for m in msgs {
        match m {
            Msg::Mouse {
                msg,
                x,
                y,
                wparam,
                again,
            } => {
                let h = match captured {
                    Some(h) => h,
                    None => window_at(&own, x, y)?,
                };
                captured = (wparam != 0).then_some(h);
                let mut client = point(x, y);
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                let msg = if again { double_click(h, msg) } else { msg };
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let h = window_at(&own, x, y)?;
                let screen = point(x, y);
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
            }
            Msg::Key { msg, vk } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(&own)?),
                };
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(&own)?),
                };
                post(h, background::WM_CHAR, unit as usize, 1)?;
            }
            Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    Ok("posted")
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// Records in one SendInput call. Some apps lose characters of a long text
/// that arrives in one go.
const SEND_CHUNK: usize = 32;
const SEND_PAUSE: Duration = Duration::from_millis(5);

/// Returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    let mut sent = 0;
    for (i, chunk) in inputs.chunks(SEND_CHUNK).enumerate() {
        if i > 0 {
            std::thread::sleep(SEND_PAUSE);
        }
        // SAFETY: a slice of fully initialized INPUT records.
        let n = unsafe { SendInput(chunk, size_of::<INPUT>() as i32) } as usize;
        sent += n;
        if n < chunk.len() {
            break;
        }
    }
    sent
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Target) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        // The pointer and the keys stay on the target, as in background
        // mode. Checked before anything is sent.
        let own = own_windows(target);
        let mut cursor = POINT::default();
        // SAFETY: plain reads; results are checked before use.
        let front = unsafe {
            let _ = GetCursorPos(&mut cursor);
            GetForegroundWindow()
        };
        // SAFETY: a plain query; the window is checked against the target.
        let on_target = |x: f64, y: f64| in_target(unsafe { WindowFromPoint(point(x, y)) }, &own);
        keys::require_on_target(
            events,
            (cursor.x as f64, cursor.y as f64),
            &on_target,
            in_target(front, &own),
        )?;
        let (screen, layout) = screen_and_layout();
        keys::drive(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
        )?;
        Ok("real input")
    }
}

impl Input for WinInput {
    fn post(&mut self, events: &[PlannedEvent], mode: Mode, target: Target) -> Result<&'static str, String> {
        match mode {
            Mode::Background => background(events, target),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn activate(&mut self, target: Target) -> Result<(), String> {
        let main = probe::hwnd(target.window as isize);
        // SAFETY: plain queries; showing is asked of the window's own thread.
        unsafe {
            if IsIconic(main).as_bool() {
                let _ = ShowWindowAsync(main, SW_RESTORE);
                std::thread::sleep(ACTIVATE_WAIT);
            }
        }
        let own = own_windows(target);
        let (top, _) = own.first().ok_or("off_target_window: the window is not on screen")?;
        let top = probe::hwnd(*top as isize);
        for attempt in 0..2 {
            // SAFETY: plain queries and a request Windows may refuse.
            unsafe {
                if in_target(GetForegroundWindow(), &own) {
                    return Ok(());
                }
                if attempt == 1 {
                    // Windows lets the program that sent the last input take
                    // the foreground; an empty mouse event changes nothing else.
                    send(&[Record::Mouse {
                        dx: 0,
                        dy: 0,
                        data: 0,
                        flags: 0,
                    }]);
                }
                let _ = SetForegroundWindow(top);
            }
            let deadline = Instant::now() + ACTIVATE_WAIT;
            while Instant::now() < deadline {
                // SAFETY: a plain query.
                if in_target(unsafe { GetForegroundWindow() }, &own) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err("off_target_window: Windows did not let the window come to the front; click it once and try again".into())
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::let_go_records)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, layout) = screen_and_layout();
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}
