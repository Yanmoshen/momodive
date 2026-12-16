//! UI Automation elements to the core's accessibility nodes, pure: `win::ax`
//! reads the properties and hands them here, so the mapping and the choice of
//! a pattern are tested without a desktop.

use momodive_core::backend::AxAction;
use momodive_core::privacy::AxNode;

/// UIA_*ControlTypeId values.
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const MENU_ITEM: i32 = 50011;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TREE_ITEM: i32 = 50024;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
}

pub fn role(control_type: i32) -> &'static str {
    use control::*;
    match control_type {
        BUTTON | SPLIT_BUTTON => "button",
        EDIT => "field",
        DOCUMENT => "document", // a whole page or document
        HYPERLINK => "link",
        TAB_ITEM => "tab",
        MENU_ITEM => "menuitem",
        DATA_ITEM => "cell",
        LIST_ITEM | TREE_ITEM => "row",
        CHECK_BOX => "checkbox",
        RADIO_BUTTON => "radio",
        COMBO_BOX => "combobox",
        SLIDER | SPINNER => "slider",
        TEXT => "text",
        IMAGE => "image",
        WINDOW => "window",
        _ => "group",
    }
}

/// UIA_*PropertyId values the backend's one cache request holds. The value
/// (ValuePattern.Value) is deliberately not cached: it is read afterwards for
/// text fields only, and never for a password field or anything under it.
pub mod property {
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const NAME: i32 = 30005;
    pub const IS_ENABLED: i32 = 30010;
    pub const AUTOMATION_ID: i32 = 30011;
    pub const HELP_TEXT: i32 = 30013;
    pub const IS_PASSWORD: i32 = 30019;
    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    /// Windows 10 1809 and later; the backend goes on without it.
    pub const IS_DIALOG: i32 = 30174;

    pub const CACHED: [i32; 8] = [
        BOUNDING_RECTANGLE,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
        NATIVE_WINDOW_HANDLE,
    ];
}

/// Longest field value put in an element table.
pub const MAX_VALUE_CHARS: usize = 200;

/// Is the value of this element read for the table? Text fields and combo
/// boxes only, never a password field.
pub fn reads_value(control_type: i32, is_password: bool) -> bool {
    !is_password && matches!(control_type, control::EDIT | control::COMBO_BOX)
}

/// A field value as the table holds it.
pub fn clip_value(v: &str) -> String {
    v.chars().take(MAX_VALUE_CHARS).collect()
}

/// The properties of one element, as the backend reads them.
#[derive(Debug, Clone, Default)]
pub struct Props {
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub help_text: String,
    /// ValuePattern.Value; never read for password fields.
    pub value: Option<String>,
    pub is_enabled: bool,
    pub is_password: bool,
    pub is_dialog: bool,
}

fn non_empty(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

/// One node, without its children. `secondary`: it is the root of a window
/// other than the target's main one (an owned window is a dialog).
pub fn node(p: &Props, rect: [i64; 4], layer: usize, handle: usize, secondary: bool) -> AxNode {
    AxNode {
        role: role(p.control_type).to_string(),
        title: non_empty(&p.name),
        label: non_empty(&p.help_text).filter(|l| *l != p.name),
        id: non_empty(&p.automation_id),
        value: if p.is_password { None } else { p.value.clone() },
        enabled: p.is_enabled,
        secure: p.is_password,
        dialog: p.is_dialog || (secondary && p.control_type == control::WINDOW),
        layer,
        handle,
        rect,
        children: Vec::new(),
    }
}

/// The layer of an element that is a native window of its own: the window's
/// place in the view when it is one of the view's top-level windows, the
/// parent's when it is a child window inside them, or None when it belongs
/// to some other window and is not to be read. `root` is the top-level window
/// around it (GetAncestor GA_ROOT).
pub fn window_layer(hwnd: i64, root: i64, view: &[i64], parent: usize) -> Option<usize> {
    if let Some(i) = view.iter().position(|w| *w == hwnd) {
        return Some(i);
    }
    view.contains(&root).then_some(parent)
}

/// The control patterns an element supports, asked at act time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    /// LegacyIAccessiblePattern: classic Win32 controls that offer none of
    /// the patterns above still have a default action.
    pub default_action: bool,
}

/// What the backend does through UI Automation for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaAct {
    Invoke,
    Toggle,
    Select,
    /// Expand, or collapse when it is expanded.
    ExpandCollapse,
    /// LegacyIAccessiblePattern.DoDefaultAction: the last press fallback.
    DefaultAction,
    Focus,
    /// ValuePattern.SetValue with the whole new value.
    SetValue(String),
}

impl UiaAct {
    /// How it was done, for the report.
    pub fn via(&self) -> &'static str {
        match self {
            UiaAct::Invoke | UiaAct::DefaultAction => "pressed",
            UiaAct::Toggle => "toggled",
            UiaAct::Select => "selected",
            UiaAct::ExpandCollapse => "opened or closed",
            UiaAct::Focus => "focused",
            UiaAct::SetValue(_) => "typed",
        }
    }
}

const NO_FOCUS: &str = "focusing a field would bring the window to the front, which background work never does; \
                        use type #N or set #N to write in it, or click X Y";

/// Pick the pattern for an action, without the pointer. `current` is the
/// field's value read just before; typed text is added to it. `drive` allows
/// SetFocus, which brings the window to the front. One action is chosen here,
/// never a try-and-fall-through.
pub fn plan_act(
    role: &str,
    p: Patterns,
    action: &AxAction,
    current: Option<&str>,
    drive: bool,
) -> Result<UiaAct, String> {
    let field = matches!(role, "field" | "combobox" | "document");
    Ok(match action {
        AxAction::Focus if drive => UiaAct::Focus,
        AxAction::Focus => return Err(NO_FOCUS.into()),
        // A drop-down opens; a text field can only be focused.
        AxAction::Press if role == "combobox" && p.expand_collapse => UiaAct::ExpandCollapse,
        AxAction::Press if field && drive => UiaAct::Focus,
        AxAction::Press if field => return Err(NO_FOCUS.into()),
        AxAction::Press if p.invoke => UiaAct::Invoke,
        AxAction::Press if p.toggle => UiaAct::Toggle,
        AxAction::Press if p.selection_item => UiaAct::Select,
        AxAction::Press if p.expand_collapse => UiaAct::ExpandCollapse,
        AxAction::Press if p.default_action => UiaAct::DefaultAction,
        AxAction::Press => return Err("the element has no press action; click it at its place in the image".into()),
        AxAction::Insert(text) if p.value => {
            let current = current.ok_or("the field's current text could not be read")?;
            UiaAct::SetValue(format!("{current}{text}"))
        }
        AxAction::Replace(text) if p.value => UiaAct::SetValue(text.clone()),
        AxAction::Insert(_) | AxAction::Replace(_) => {
            return Err(
                "the element does not take text directly; click it at its place in the image, then type \"text\""
                    .into(),
            );
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: Patterns = Patterns {
        invoke: true,
        toggle: true,
        selection_item: true,
        expand_collapse: true,
        value: true,
        default_action: true,
    };

    #[test]
    fn properties_become_a_node() {
        let p = Props {
            control_type: control::BUTTON,
            name: "Save".into(),
            help_text: "Save the file".into(),
            automation_id: " ".into(),
            is_enabled: true,
            ..Default::default()
        };
        let n = node(&p, [1, 2, 3, 4], 1, 7, false);
        assert_eq!((n.role.as_str(), n.title.as_deref()), ("button", Some("Save")));
        assert_eq!((n.label.as_deref(), n.id), (Some("Save the file"), None));
        assert_eq!((n.layer, n.handle, n.rect, n.enabled), (1, 7, [1, 2, 3, 4], true));
        assert!(!n.dialog && !n.secure);
        // A tooltip that repeats the name adds nothing.
        let same = Props {
            help_text: "Save".into(),
            ..p
        };
        assert_eq!(node(&same, [0; 4], 0, 0, false).label, None);
    }

    #[test]
    fn password_fields_keep_no_value() {
        let p = Props {
            control_type: control::EDIT,
            is_password: true,
            value: Some("hunter2".into()),
            ..Default::default()
        };
        let n = node(&p, [0; 4], 0, 0, false);
        assert!(n.secure && n.value.is_none());
        assert!(!reads_value(control::EDIT, true));
        assert!(reads_value(control::EDIT, false) && !reads_value(control::BUTTON, false));
        assert_eq!(clip_value(&"字".repeat(500)).chars().count(), MAX_VALUE_CHARS);
    }

    #[test]
    fn owned_windows_are_dialogs() {
        let window = Props {
            control_type: control::WINDOW,
            ..Default::default()
        };
        assert!(node(&window, [0; 4], 0, 0, true).dialog);
        assert!(!node(&window, [0; 4], 0, 0, false).dialog);
        let marked = Props {
            is_dialog: true,
            ..Default::default()
        };
        assert!(node(&marked, [0; 4], 0, 0, false).dialog, "a web page's dialog");
    }

    #[test]
    fn native_windows_find_their_layer_or_are_left_out() {
        let view = [11, 10]; // a dialog above the main window
        assert_eq!(
            window_layer(11, 11, &view, 1),
            Some(0),
            "the dialog inside the main tree"
        );
        assert_eq!(window_layer(55, 10, &view, 1), Some(1), "an embedded browser");
        assert_eq!(window_layer(77, 77, &view, 1), None, "another app's window");
    }

    #[test]
    fn presses_pick_one_pattern() {
        let press = |role: &str, p: Patterns, drive| plan_act(role, p, &AxAction::Press, None, drive);
        assert_eq!(press("button", FULL, false), Ok(UiaAct::Invoke));
        let no_invoke = Patterns { invoke: false, ..FULL };
        assert_eq!(press("checkbox", no_invoke, false), Ok(UiaAct::Toggle));
        let select = Patterns {
            toggle: false,
            ..no_invoke
        };
        assert_eq!(press("row", select, false), Ok(UiaAct::Select));
        let legacy = Patterns {
            default_action: true,
            ..Default::default()
        };
        assert_eq!(press("button", legacy, false), Ok(UiaAct::DefaultAction));
        assert!(press("text", Patterns::default(), false).is_err());
        assert_eq!(press("combobox", FULL, false), Ok(UiaAct::ExpandCollapse));
    }

    #[test]
    fn background_work_never_focuses() {
        for role in ["field", "document"] {
            assert!(plan_act(role, FULL, &AxAction::Press, None, false).is_err());
            assert_eq!(plan_act(role, FULL, &AxAction::Press, None, true), Ok(UiaAct::Focus));
        }
        assert!(plan_act("button", FULL, &AxAction::Focus, None, false).is_err());
        assert_eq!(
            plan_act("button", FULL, &AxAction::Focus, None, true),
            Ok(UiaAct::Focus)
        );
    }

    #[test]
    fn text_is_added_or_replaced() {
        let insert = AxAction::Insert(" there".into());
        assert_eq!(
            plan_act("field", FULL, &insert, Some("hi"), false),
            Ok(UiaAct::SetValue("hi there".into()))
        );
        assert!(plan_act("field", FULL, &insert, None, false).is_err());
        let replace = AxAction::Replace("new".into());
        assert_eq!(
            plan_act("field", FULL, &replace, Some("hi"), false),
            Ok(UiaAct::SetValue("new".into()))
        );
        assert!(plan_act("document", Patterns::default(), &replace, None, false).is_err());
    }
}
