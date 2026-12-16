//! Top-level windows and process identity, pure: `win::probe` reads the raw
//! values with EnumWindows, GetAncestor, DwmGetWindowAttribute and friends
//! and hands them here, so every decision about what counts as a window, who
//! owns it and who runs the agent is tested without a desktop.

use std::collections::{HashMap, HashSet};

use momodive_core::privacy::{Process, WindowInfo};

/// A FILETIME (100 ns ticks since 1601) as one number: the process creation
/// time that pins a pid to one process instance.
pub fn filetime(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// One top-level window as EnumWindows reports it, in z-order (topmost first).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub thread: u32,
    pub title: String,
    /// GetClassNameW.
    pub class: String,
    /// GetAncestor(GA_ROOTOWNER): itself when no window owns it.
    pub root: isize,
    pub visible: bool,
    /// DWMWA_CLOAKED: on another virtual desktop, or a suspended Store app.
    pub cloaked: bool,
    pub iconic: bool,
    /// WS_EX_TOOLWINDOW without WS_EX_APPWINDOW.
    pub tool: bool,
    /// WS_EX_NOACTIVATE.
    pub noactivate: bool,
    /// WS_POPUP.
    pub popup: bool,
    /// DWMWA_EXTENDED_FRAME_BOUNDS: `[left, top, right, bottom]` in physical
    /// pixels, without the invisible resize borders.
    pub bounds: [i32; 4],
    /// A Store app frame's child windows as (class, pid, hwnd); empty otherwise.
    pub hosted: Vec<(String, u32, isize)>,
    /// The window's own process image is ApplicationFrameHost.exe (read only
    /// for windows of FRAME_HOST_CLASS).
    pub frame_host: bool,
}

/// The frame every Store (UWP) app is drawn in. It belongs to
/// ApplicationFrameHost.exe, which all Store apps share.
pub const FRAME_HOST_CLASS: &str = "ApplicationFrameWindow";
/// The Store app's own window inside that frame, owned by the app's process.
pub const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";
const FRAME_HOST_IMAGE: &str = "ApplicationFrameHost.exe";

/// Windows of the shell itself: the desktop, the task bar, the start menu.
const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
    CORE_WINDOW_CLASS,
];
/// The class of every Win32 menu.
const MENU_CLASS: &str = "#32768";
const TERMINAL_CLASSES: &[&str] = &["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS", "mintty"];
const TERMINAL_APPS: &[&str] = &[
    "windowsterminal",
    "windowsterminalpreview",
    "cmd",
    "powershell",
    "pwsh",
    "conhost",
    "openconsole",
    "mintty",
    "alacritty",
    "wezterm-gui",
    "kitty",
    "hyper",
    "tabby",
    "putty",
    "kitty_portable",
    "mobaxterm",
    "xshell",
    "securecrt",
    "termius",
    "finalshell",
];

/// The file name of an image path without `.exe`, as people name the app.
pub fn app_name(image_path: &str) -> String {
    let file = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    let cut = file.len().saturating_sub(4);
    match file.get(cut..) {
        Some(ext) if ext.eq_ignore_ascii_case(".exe") => file[..cut].to_string(),
        _ => file.to_string(),
    }
}

/// The image path names the Store frame host (any folder, any case).
pub fn is_frame_host_image(image_path: &str) -> bool {
    image_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|f| f.eq_ignore_ascii_case(FRAME_HOST_IMAGE))
}

/// The app process a top-level window belongs to, and the window UI
/// Automation starts from. A Store app frame is attributed to the app's own
/// process through its CoreWindow child, so binding Calculator never binds
/// the frame host that draws every Store app. Only a window whose class is
/// the frame's *and* whose process is ApplicationFrameHost.exe is
/// re-attributed: any other program can register that class name.
pub fn owner(w: &RawWindow) -> (u32, isize) {
    if w.class == FRAME_HOST_CLASS
        && w.frame_host
        && let Some((_, pid, hwnd)) = w
            .hosted
            .iter()
            .find(|(class, pid, _)| class == CORE_WINDOW_CLASS && *pid != w.pid)
    {
        return (*pid, *hwnd);
    }
    (w.pid, w.hwnd)
}

impl RawWindow {
    fn has_size(&self) -> bool {
        self.bounds[2] > self.bounds[0] && self.bounds[3] > self.bounds[1]
    }

    pub fn on_screen(&self) -> bool {
        self.visible && !self.cloaked && !self.iconic && self.has_size()
    }

    pub fn rect(&self) -> [f64; 4] {
        let [l, t, r, b] = self.bounds;
        [l as f64, t as f64, (r - l) as f64, (b - t) as f64]
    }

    /// What a person would call a window: titled, with no owner, not the
    /// shell's, on this desktop or minimized.
    fn listed(&self) -> bool {
        self.visible
            && !self.cloaked
            && !self.tool
            && self.root == self.hwnd
            && !self.title.trim().is_empty()
            && !SHELL_CLASSES.contains(&self.class.as_str())
            && (self.iconic || self.has_size())
    }

    /// A menu or dropdown that names no owner: it goes with the window whose
    /// thread shows it.
    fn transient(&self) -> bool {
        self.root == self.hwnd
            && !self.listed()
            && !SHELL_CLASSES.contains(&self.class.as_str())
            && (self.class == MENU_CLASS || (self.popup && (self.tool || self.noactivate)))
    }
}

pub fn is_terminal(app: &str, class: &str) -> bool {
    TERMINAL_CLASSES.contains(&class) || TERMINAL_APPS.iter().any(|t| t.eq_ignore_ascii_case(app))
}

/// What [`window_infos`] asks the OS about a process.
pub struct Processes<'a> {
    pub start_time: &'a dyn Fn(u32) -> Option<u64>,
    /// QueryFullProcessImageNameW.
    pub image: &'a dyn Fn(u32) -> Option<String>,
    /// The programs momodive was started from ([`ancestors`]).
    pub hosts: &'a HashSet<u32>,
}

/// Visible windows with the app instance that owns them, topmost first.
/// Windows whose process cannot be read are left out: they could never be
/// told from a later process with the same pid.
pub fn window_infos(raws: &[RawWindow], foreground: isize, p: &Processes) -> Vec<WindowInfo> {
    raws.iter()
        .filter(|w| w.visible)
        .filter_map(|w| {
            let (pid, _) = owner(w);
            let start_time = (p.start_time)(pid)?;
            let app = (p.image)(pid).map(|i| app_name(&i)).unwrap_or_default();
            Some(WindowInfo {
                id: w.hwnd as i64,
                owner: Process { pid, start_time },
                title: w.title.clone(),
                root: w.root as i64,
                thread: w.thread,
                rect: w.rect(),
                on_screen: w.on_screen(),
                minimized: w.iconic,
                foreground: w.hwnd == foreground,
                listed: w.listed(),
                transient: w.transient(),
                terminal: is_terminal(&app, &w.class),
                hosts_agent: p.hosts.contains(&pid),
                app,
            })
        })
        .collect()
}

/// The programs this process was started from: the agent, its shell, the
/// terminal or editor around them. `parents` maps a pid to its parent's pid
/// and its own image name (a ToolHelp snapshot).
///
/// A parent that started after its child is another process that got the same
/// pid later. The walk stops at the shell and the system: everything the user
/// starts hangs off explorer.exe.
pub fn ancestors(
    me: u32,
    parents: &HashMap<u32, (u32, String)>,
    start_time: &dyn Fn(u32) -> Option<u64>,
) -> HashSet<u32> {
    const STOP: [&str; 5] = ["explorer", "svchost", "services", "wininit", "userinit"];
    let mut found = HashSet::new();
    let mut pid = me;
    while let Some((parent, _)) = parents.get(&pid) {
        let Some((_, name)) = parents.get(parent) else { break };
        let older = match (start_time(*parent), start_time(pid)) {
            (Some(p), Some(c)) => p <= c,
            _ => false,
        };
        let stop = STOP.iter().any(|s| s.eq_ignore_ascii_case(&app_name(name)));
        if !older || stop || *parent == 0 || *parent == me || !found.insert(*parent) {
            break;
        }
        pid = *parent;
    }
    found
}

/// The first non-null window of `candidates` (focus, caret, active), else
/// `fallback` (the target's topmost window). Background keys go there.
pub fn first_window(candidates: &[isize], fallback: isize) -> isize {
    candidates.iter().copied().find(|h| *h != 0).unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(hwnd: isize, pid: u32, bounds: [i32; 4]) -> RawWindow {
        RawWindow {
            hwnd,
            root: hwnd,
            pid,
            thread: 1,
            title: "Title".into(),
            visible: true,
            bounds,
            ..Default::default()
        }
    }

    fn infos(raws: &[RawWindow]) -> Vec<WindowInfo> {
        let hosts = HashSet::from([30]);
        let image = |pid: u32| {
            Some(match pid {
                20 => r"C:\Windows\System32\cmd.exe".to_string(),
                _ => format!(r"C:\Apps\App{pid}.EXE"),
            })
        };
        window_infos(
            raws,
            2,
            &Processes {
                start_time: &|pid| (pid != 99).then_some(pid as u64 * 1000),
                image: &image,
                hosts: &hosts,
            },
        )
    }

    #[test]
    fn filetime_joins_the_halves() {
        assert_eq!(filetime(0x0000_0001, 0x01DB_0000), 0x01DB_0000_0000_0001);
    }

    #[test]
    fn windows_carry_their_app_and_state() {
        let mut minimized = raw(4, 10, [-32000, -32000, -31840, -31972]);
        minimized.iconic = true;
        let mut hidden = raw(5, 10, [0, 0, 100, 100]);
        hidden.visible = false;
        let raws = [
            raw(1, 10, [100, 50, 500, 350]),
            raw(2, 20, [0, 0, 10, 10]),
            raw(3, 30, [0, 0, 10, 10]),
            minimized,
            hidden,
            raw(6, 99, [0, 0, 10, 10]),
        ];
        let list = infos(&raws);
        assert_eq!(list.iter().map(|w| w.id).collect::<Vec<_>>(), [1, 2, 3, 4]);
        let w = &list[0];
        assert_eq!((w.app.as_str(), w.rect), ("App10", [100.0, 50.0, 400.0, 300.0]));
        assert_eq!(
            w.owner,
            Process {
                pid: 10,
                start_time: 10_000
            }
        );
        assert!(w.on_screen && w.listed && !w.terminal && !w.foreground && !w.hosts_agent);
        assert!(list[1].terminal && list[1].foreground);
        assert!(list[2].hosts_agent);
        assert!(list[3].minimized && list[3].listed && !list[3].on_screen);
    }

    #[test]
    fn only_windows_people_know_are_listed() {
        let ok = raw(1, 10, [0, 0, 100, 100]);
        let listed = |f: &dyn Fn(&mut RawWindow)| {
            let mut w = ok.clone();
            f(&mut w);
            infos(&[w]).first().is_some_and(|w| w.listed)
        };
        assert!(listed(&|_| {}));
        assert!(!listed(&|w| w.title = " ".into()));
        assert!(!listed(&|w| w.cloaked = true));
        assert!(!listed(&|w| w.tool = true));
        assert!(!listed(&|w| w.root = 9), "a dialog goes with its owner");
        assert!(!listed(&|w| w.class = "Progman".into()));
        assert!(!listed(&|w| w.bounds = [5, 5, 5, 5]));
    }

    #[test]
    fn ownerless_menus_are_transient() {
        let transient = |f: &dyn Fn(&mut RawWindow)| {
            let mut w = raw(1, 10, [0, 0, 100, 100]);
            w.title.clear();
            f(&mut w);
            infos(&[w])[0].transient
        };
        assert!(transient(&|w| w.class = "#32768".into()));
        assert!(transient(&|w| (w.popup, w.tool) = (true, true)));
        assert!(!transient(&|w| w.popup = true), "could be a full-screen window");
        assert!(!transient(&|w| {
            w.class = "#32768".into();
            w.root = 9;
        }));
        assert!(!transient(&|w| {
            (w.popup, w.tool) = (true, true);
            w.class = "Shell_TrayWnd".into();
        }));
    }

    #[test]
    fn a_store_app_is_its_own_process_not_the_frame_host() {
        let mut w = raw(1, 50, [0, 0, 100, 100]);
        w.class = FRAME_HOST_CLASS.into();
        w.hosted = vec![
            ("Other".into(), 50, 7),
            (CORE_WINDOW_CLASS.into(), 60, 8),
        ];
        assert_eq!(owner(&w), (50, 1), "another program registered that class");
        w.frame_host = true;
        assert_eq!(owner(&w), (60, 8));
        w.hosted.clear();
        assert_eq!(owner(&w), (50, 1), "suspended: nobody's");
        assert!(is_frame_host_image(r"C:\Windows\System32\applicationframehost.EXE"));
        assert!(!is_frame_host_image(r"C:\x\NotApplicationFrameHost.exe"));
    }

    #[test]
    fn app_names_come_from_the_image_path() {
        assert_eq!(app_name(r"C:\Windows\notepad.exe"), "notepad");
        assert_eq!(app_name("Notepad.EXE"), "Notepad");
        assert_eq!(app_name("微信"), "微信");
        assert_eq!(app_name("a"), "a");
    }

    #[test]
    fn the_agents_hosts_are_its_ancestors_up_to_the_shell() {
        let tree = [
            (5, 4, "momodive.exe"),
            (4, 3, "claude.exe"),
            (3, 2, "pwsh.exe"),
            (2, 1, "WindowsTerminal.exe"),
            (1, 90, "explorer.exe"),
            (90, 0, "winlogon.exe"),
        ];
        let parents: HashMap<u32, (u32, String)> = tree.iter().map(|(p, q, n)| (*p, (*q, n.to_string()))).collect();
        let age = |pid: u32| Some(u64::from(pid));
        assert_eq!(ancestors(5, &parents, &age), HashSet::from([4, 3, 2]));
        // pid 3 is a newer process: the real parent is gone.
        let reused = |pid: u32| Some(if pid == 3 { 100 } else { u64::from(pid) });
        assert_eq!(ancestors(5, &parents, &reused), HashSet::from([4]));
        // A cycle ends.
        let looped = HashMap::from([(5, (4, "a.exe".to_string())), (4, (5, "b.exe".to_string()))]);
        assert_eq!(ancestors(5, &looped, &|_| Some(1)), HashSet::from([4]));
    }

    #[test]
    fn keys_go_to_the_first_known_window() {
        assert_eq!(first_window(&[0, 7, 8], 1), 7);
        assert_eq!(first_window(&[0, 0, 0], 1), 1);
    }
}
