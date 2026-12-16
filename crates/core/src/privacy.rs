//! What may be captured and read: one window the caller picked, with the
//! dialogs, menus and popups that belong to it. Nothing else.
//!
//! A window is bound to one app instance (pid plus process start time), so a
//! reused handle or pid is never mistaken for it. No visible window means no
//! frame; there is no fallback to the whole screen. Elements are read from
//! those windows only, and password fields and everything under them are never
//! listed.

use crate::types::{AxElement, contains};

/// One app instance. A pid alone can be reused; the start time pins it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Process {
    pub pid: u32,
    /// The process creation time (FILETIME ticks).
    pub start_time: u64,
}

/// The window the caller works in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Target {
    pub process: Process,
    /// The top-level window's handle.
    pub window: i64,
}

/// A visible top-level window as the OS lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: i64,
    pub owner: Process,
    /// The executable's file name without `.exe`.
    pub app: String,
    pub title: String,
    /// The window at the top of its owner chain; its own id when it has none.
    pub root: i64,
    pub thread: u32,
    /// `[x, y, w, h]` in screen pixels.
    pub rect: [f64; 4],
    /// Visible pixels: not minimized, not on another virtual desktop.
    pub on_screen: bool,
    pub minimized: bool,
    pub foreground: bool,
    /// A window people would call a window: titled, on the task bar.
    pub listed: bool,
    /// A menu, dropdown or tooltip with no owner of its own.
    pub transient: bool,
    /// A terminal: what is typed there runs.
    pub terminal: bool,
    /// The window of the program that started momodive (the terminal or
    /// editor the agent runs in): acting there can approve the agent itself.
    pub hosts_agent: bool,
}

/// The target's windows, topmost first: the window itself, what it owns, and
/// the ownerless menus its own thread shows.
pub fn scope(target: Target, windows: &[WindowInfo]) -> Vec<&WindowInfo> {
    let Some(main) = windows
        .iter()
        .find(|w| w.id == target.window && w.owner == target.process)
    else {
        return Vec::new();
    };
    windows
        .iter()
        .filter(|w| w.owner == target.process)
        .filter(|w| w.id == main.id || w.root == main.id || (w.transient && w.root == w.id && w.thread == main.thread))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Gone,
    Minimized,
    Hidden,
}

impl Refusal {
    pub fn message(&self) -> &'static str {
        match self {
            Refusal::Gone => "the window is closed; call list_windows again",
            Refusal::Minimized => {
                "the window is minimized, so there is nothing to see; call observe with restore: true to show it \
                 without bringing it to the front"
            }
            Refusal::Hidden => "the window is not visible (it may be on another virtual desktop)",
        }
    }
}

pub fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

/// What one frame shows: the target's windows and the box around them.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub target: Target,
    /// Handle and rect of each window on screen, topmost first.
    pub windows: Vec<(i64, [f64; 4])>,
    /// `[x, y, w, h]` in screen pixels, cut at the edge of the virtual screen.
    pub region: [f64; 4],
}

impl View {
    /// The windows' rects in pixels of a frame of this region.
    pub fn frame_rects(&self, frame: [u32; 2]) -> Vec<[i64; 4]> {
        self.windows
            .iter()
            .map(|(_, r)| to_frame(*r, self.region, frame))
            .collect()
    }
}

/// A screen rect in pixels of the frame that shows `region` at `frame` size.
pub fn to_frame(rect: [f64; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((rect[0] - region[0]) * sx).round() as i64,
        ((rect[1] - region[1]) * sy).round() as i64,
        (rect[2] * sx).round() as i64,
        (rect[3] * sy).round() as i64,
    ]
}

/// Decide what a frame of the target may show.
pub fn view(target: Target, windows: &[WindowInfo], screen: [f64; 4]) -> Result<View, Refusal> {
    let mine = scope(target, windows);
    let main = mine.iter().find(|w| w.id == target.window).ok_or(Refusal::Gone)?;
    if main.minimized {
        return Err(Refusal::Minimized);
    }
    let shown: Vec<(i64, [f64; 4])> = mine
        .iter()
        .filter(|w| w.on_screen && intersect(w.rect, screen).is_some())
        .map(|w| (w.id, w.rect))
        .collect();
    let (mut x1, mut y1, mut x2, mut y2) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for r in shown.iter().filter_map(|(_, r)| intersect(*r, screen)) {
        x1 = x1.min(r[0]);
        y1 = y1.min(r[1]);
        x2 = x2.max(r[0] + r[2]);
        y2 = y2.max(r[1] + r[3]);
    }
    if shown.is_empty() {
        return Err(Refusal::Hidden);
    }
    Ok(View {
        target,
        windows: shown,
        region: [x1, y1, x2 - x1, y2 - y1],
    })
}

/// Answers whether a pid is still the same process.
pub trait ProcessProbe {
    fn start_time(&self, pid: u32) -> Option<u64>;
}

/// Checked before a frame is handed out: it came from the target, and the
/// target is still the same process.
pub fn check_frame(target: Target, owner: Process, probe: &dyn ProcessProbe) -> Result<(), String> {
    if owner != target.process {
        return Err("the captured pixels are not from the target window".into());
    }
    if probe.start_time(target.process.pid) != Some(target.process.start_time) {
        return Err("the app has exited".into());
    }
    Ok(())
}

/// One accessibility node as a backend reads it, rect in frame pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxNode {
    /// button, field, link, tab, menuitem, cell, row, checkbox, radio,
    /// combobox, slider, document, text, image, group, window.
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub id: Option<String>,
    pub value: Option<String>,
    pub enabled: bool,
    /// Password or other protected text: never listed, nor anything under it.
    pub secure: bool,
    /// A dialog: its text tells what its buttons do.
    pub dialog: bool,
    /// Which window of the view it is in, 0 the topmost.
    pub layer: usize,
    /// The backend's own number for it.
    pub handle: usize,
    pub rect: [i64; 4],
    pub children: Vec<AxNode>,
}

/// Elements shown to the model; the rest are counted.
pub const MAX_LISTED: usize = 150;
/// Longest dialog text kept for the safety gate.
const MAX_DIALOG_CHARS: usize = 400;
const CONTROLS: [&str; 12] = [
    "button", "field", "link", "tab", "menuitem", "cell", "row", "checkbox", "radio", "combobox", "slider", "document",
];
const CONTENT: [&str; 2] = ["text", "image"];

/// A view's elements and where its password fields are.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    /// Enabled controls, then disabled ones, then text and images, each in
    /// reading order, numbered from 1.
    pub elements: Vec<AxElement>,
    /// Password fields, with the window they are in: never listed, but a
    /// click there has to ask.
    pub secure: Vec<(usize, [i64; 4])>,
    /// The windows' rects in the frame, topmost first.
    windows: Vec<[i64; 4]>,
}

impl Table {
    /// Build the table. Password fields and everything under them, and nodes
    /// whose centre is outside the frame, are dropped.
    pub fn build(roots: &[AxNode], view: &View, frame: [u32; 2]) -> Table {
        let mut b = Builder {
            frame,
            found: Vec::new(),
            secure: Vec::new(),
        };
        for r in roots {
            b.walk(r, None);
        }
        b.found.sort_by_key(|(g, e)| (*g, e.y, e.x));
        let elements = b
            .found
            .into_iter()
            .enumerate()
            .map(|(i, (_, e))| AxElement { n: i as u32 + 1, ..e })
            .collect();
        Table {
            elements,
            secure: b.secure,
            windows: view.frame_rects(frame),
        }
    }

    /// The topmost window at a point: what is under it cannot be hit.
    fn layer_at(&self, x: i64, y: i64) -> Option<usize> {
        self.windows.iter().position(|r| contains(*r, x, y))
    }

    pub fn get(&self, n: u32) -> Option<&AxElement> {
        self.elements.get((n as usize).checked_sub(1)?)
    }

    /// What a click at a point lands on: the smallest control there, or
    /// without one the text or image, then the page around it.
    pub fn at(&self, x: i64, y: i64) -> Vec<&AxElement> {
        let rank = |e: &AxElement| match e.role.as_str() {
            "document" => 2,
            r if CONTENT.contains(&r) => 1,
            _ => 0,
        };
        let Some(layer) = self.layer_at(x, y) else {
            return Vec::new();
        };
        let mut hit: Vec<&AxElement> = self
            .elements
            .iter()
            .filter(|e| e.layer == layer && e.contains(x, y))
            .collect();
        hit.sort_by_key(|e| (rank(e), e.w * e.h));
        let keep = if hit.first().is_some_and(|e| rank(e) == 0) {
            1
        } else {
            2
        };
        hit.truncate(keep);
        hit
    }

    pub fn password_at(&self, x: i64, y: i64) -> bool {
        let layer = self.layer_at(x, y);
        self.secure.iter().any(|(l, r)| Some(*l) == layer && contains(*r, x, y))
    }
}

struct Builder {
    frame: [u32; 2],
    found: Vec<(u8, AxElement)>,
    secure: Vec<(usize, [i64; 4])>,
}

impl Builder {
    fn walk(&mut self, n: &AxNode, dialog: Option<&str>) {
        if n.secure {
            self.secure.push((n.layer, n.rect));
            return; // and everything under it
        }
        let own;
        let dialog = if n.dialog {
            own = dialog_text(n);
            Some(own.as_str())
        } else {
            dialog
        };
        let (cx, cy) = (n.rect[0] + n.rect[2] / 2, n.rect[1] + n.rect[3] / 2);
        let inside = contains([0, 0, self.frame[0] as i64, self.frame[1] as i64], cx, cy);
        let group = if CONTROLS.contains(&n.role.as_str()) {
            Some(if n.enabled { 0 } else { 1 })
        } else if CONTENT.contains(&n.role.as_str()) && (n.title.is_some() || n.label.is_some()) {
            Some(2)
        } else {
            None
        };
        if let (Some(g), true) = (group, inside) {
            self.found.push((
                g,
                AxElement {
                    n: 0,
                    role: n.role.clone(),
                    title: n.title.clone(),
                    label: n.label.clone(),
                    id: n.id.clone(),
                    value: n.value.clone(),
                    enabled: n.enabled,
                    x: n.rect[0],
                    y: n.rect[1],
                    w: n.rect[2],
                    h: n.rect[3],
                    dialog: dialog.filter(|d| !d.is_empty()).map(str::to_string),
                    layer: n.layer,
                    handle: n.handle,
                },
            ));
        }
        for c in &n.children {
            self.walk(c, dialog);
        }
    }
}

/// A dialog's title and the text in it, not the names of its buttons.
fn dialog_text(n: &AxNode) -> String {
    fn walk(n: &AxNode, out: &mut Vec<String>) {
        if n.secure {
            return;
        }
        if n.role == "text" || n.role == "document" {
            out.extend(n.title.clone());
        }
        for c in &n.children {
            walk(c, out);
        }
    }
    let mut parts: Vec<String> = n.title.iter().cloned().collect();
    for c in &n.children {
        walk(c, &mut parts);
    }
    parts.join(" ").chars().take(MAX_DIALOG_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: Process = Process {
        pid: 42,
        start_time: 1000,
    };
    const OTHER: Process = Process { pid: 7, start_time: 5 };
    const TARGET: Target = Target {
        process: APP,
        window: 10,
    };
    const SCREEN: [f64; 4] = [0.0, 0.0, 1920.0, 1080.0];

    fn window(id: i64, rect: [f64; 4]) -> WindowInfo {
        WindowInfo {
            id,
            owner: APP,
            app: "app".into(),
            title: "App".into(),
            root: id,
            thread: 1,
            rect,
            on_screen: true,
            minimized: false,
            foreground: false,
            listed: true,
            transient: false,
            terminal: false,
            hosts_agent: false,
        }
    }

    fn ids(target: Target, windows: &[WindowInfo]) -> Vec<i64> {
        scope(target, windows).iter().map(|w| w.id).collect()
    }

    #[test]
    fn a_window_comes_with_its_dialogs_and_menus_only() {
        let main = window(10, [100.0, 100.0, 400.0, 300.0]);
        let dialog = WindowInfo {
            root: 10,
            ..window(11, [200.0, 200.0, 100.0, 80.0])
        };
        let menu = WindowInfo {
            transient: true,
            ..window(12, [480.0, 120.0, 60.0, 200.0])
        };
        let other_thread_menu = WindowInfo {
            thread: 2,
            ..menu.clone()
        };
        // A second window of the same app: the desktop, say, or another document.
        let second = window(13, SCREEN);
        let foreign = WindowInfo {
            owner: OTHER,
            root: 10,
            ..window(14, SCREEN)
        };
        let all = [menu.clone(), dialog, main.clone(), second, foreign];
        assert_eq!(ids(TARGET, &all), [12, 11, 10]);
        let v = view(TARGET, &all, SCREEN).unwrap();
        assert_eq!(v.region, [100.0, 100.0, 440.0, 300.0]);
        assert_eq!(v.windows.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [12, 11, 10]);
        assert_eq!(ids(TARGET, &[other_thread_menu, main.clone()]), [10]);
        // The handle now belongs to another process: not the target.
        let reused = WindowInfo { owner: OTHER, ..main };
        assert_eq!(view(TARGET, &[reused], SCREEN), Err(Refusal::Gone));
    }

    #[test]
    fn no_visible_window_means_no_frame() {
        let mut w = window(10, [100.0, 100.0, 400.0, 300.0]);
        w.on_screen = false;
        assert_eq!(view(TARGET, std::slice::from_ref(&w), SCREEN), Err(Refusal::Hidden));
        w.minimized = true;
        assert_eq!(view(TARGET, std::slice::from_ref(&w), SCREEN), Err(Refusal::Minimized));
        // Half off the screen: only the visible part.
        let w = window(10, [-100.0, 900.0, 400.0, 300.0]);
        assert_eq!(view(TARGET, &[w], SCREEN).unwrap().region, [0.0, 900.0, 300.0, 180.0]);
    }

    struct Probe(Option<u64>);
    impl ProcessProbe for Probe {
        fn start_time(&self, _: u32) -> Option<u64> {
            self.0
        }
    }

    #[test]
    fn frames_must_come_from_the_living_target() {
        assert!(check_frame(TARGET, APP, &Probe(Some(1000))).is_ok());
        assert!(check_frame(TARGET, OTHER, &Probe(Some(1000))).is_err());
        assert!(check_frame(TARGET, APP, &Probe(None)).is_err());
        assert!(
            check_frame(TARGET, APP, &Probe(Some(2000))).is_err(),
            "the pid was reused"
        );
    }

    fn node(role: &str, title: &str, rect: [i64; 4]) -> AxNode {
        AxNode {
            role: role.into(),
            title: (!title.is_empty()).then(|| title.into()),
            enabled: true,
            rect,
            ..Default::default()
        }
    }

    /// A frame of 200x200 showing these windows, topmost first, pixel for pixel.
    fn view_of(windows: &[[f64; 4]]) -> View {
        View {
            target: TARGET,
            windows: windows.iter().enumerate().map(|(i, r)| (i as i64, *r)).collect(),
            region: [0.0, 0.0, 200.0, 200.0],
        }
    }

    const WHOLE: [f64; 4] = [0.0, 0.0, 200.0, 200.0];

    #[test]
    fn the_table_orders_controls_and_drops_password_fields() {
        let mut password = node("field", "Password", [10, 50, 100, 20]);
        password.secure = true;
        password.children.push(node("text", "hunter2", [10, 50, 100, 20]));
        let mut disabled = node("button", "Later", [10, 5, 50, 20]);
        disabled.enabled = false;
        let root = AxNode {
            children: vec![
                node("text", "Heading", [10, 0, 100, 20]),
                disabled,
                node("button", "Save", [10, 90, 50, 20]),
                node("field", "Name", [10, 30, 100, 20]),
                password,
                node("button", "Outside", [900, 30, 50, 20]),
                node("image", "", [0, 0, 5, 5]),
            ],
            ..node("window", "App", [0, 0, 200, 200])
        };
        let t = Table::build(&[root], &view_of(&[WHOLE]), [200, 200]);
        let names: Vec<_> = t.elements.iter().map(|e| (e.n, e.name())).collect();
        assert_eq!(names, [(1, "Name"), (2, "Save"), (3, "Later"), (4, "Heading")]);
        assert_eq!(t.secure, [(0, [10, 50, 100, 20])]);
        assert!(t.password_at(15, 55) && !t.password_at(15, 95));
        assert_eq!(t.get(2).unwrap().name(), "Save");
        assert!(t.get(0).is_none() && t.get(9).is_none());
    }

    #[test]
    fn a_point_lands_on_the_control_not_on_its_label_or_the_page() {
        let root = AxNode {
            children: vec![
                node("button", "Send", [10, 10, 80, 30]),
                node("text", "Send", [20, 15, 40, 20]),
                node("text", "Only text", [10, 100, 80, 20]),
            ],
            ..node("document", "Page", [0, 0, 200, 200])
        };
        let t = Table::build(&[root], &view_of(&[WHOLE]), [200, 200]);
        let at = |x, y| t.at(x, y).iter().map(|e| e.describe()).collect::<Vec<_>>();
        assert_eq!(at(25, 20), [r#"button "Send""#]);
        assert_eq!(at(20, 110), [r#"text "Only text""#, r#"document "Page""#]);
        assert_eq!(at(150, 150), [r#"document "Page""#]);
        assert!(at(500, 500).is_empty());
    }

    #[test]
    fn a_point_lands_on_the_topmost_window() {
        let on = |layer, n: AxNode| AxNode { layer, ..n };
        let mut hidden_password = on(1, node("field", "", [20, 80, 40, 20]));
        hidden_password.secure = true;
        let roots = [
            on(0, node("button", "Delete", [10, 10, 80, 40])),
            on(1, node("button", "Bold", [20, 20, 20, 20])),
            hidden_password,
        ];
        // The dialog covers the top left of the main window.
        let t = Table::build(&roots, &view_of(&[[0.0, 0.0, 120.0, 120.0], WHOLE]), [200, 200]);
        assert_eq!(t.at(25, 25)[0].name(), "Delete", "not the smaller button it covers");
        assert!(!t.password_at(25, 85));
        let t = Table::build(&roots, &view_of(&[[100.0, 100.0, 50.0, 50.0], WHOLE]), [200, 200]);
        assert_eq!(t.at(25, 25)[0].name(), "Bold");
        assert!(t.password_at(25, 85));
    }

    #[test]
    fn rects_map_into_the_frame() {
        let region = [100.0, 50.0, 640.0, 400.0];
        assert_eq!(
            to_frame([120.0, 60.0, 100.0, 20.0], region, [1280, 800]),
            [40, 20, 200, 40]
        );
        assert_eq!(
            to_frame([90.0, 40.0, 10.0, 10.0], region, [1280, 800]),
            [-20, -20, 20, 20]
        );
    }

    #[test]
    fn buttons_know_the_dialog_they_are_in() {
        let dialog = AxNode {
            dialog: true,
            children: vec![
                node("text", "Delete 3 files?", [10, 10, 80, 20]),
                node("button", "OK", [10, 40, 40, 20]),
            ],
            ..node("window", "Confirm", [0, 0, 100, 100])
        };
        let help = node("button", "Help", [120, 40, 40, 20]);
        let t = Table::build(&[dialog, help], &view_of(&[WHOLE]), [200, 200]);
        assert_eq!(t.get(1).unwrap().dialog.as_deref(), Some("Confirm Delete 3 files?"));
        assert_eq!(t.get(2).unwrap().dialog, None);
    }
}
