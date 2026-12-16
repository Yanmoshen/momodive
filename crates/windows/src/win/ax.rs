//! UI Automation on the view's windows only: ElementFromHandleBuildCache on
//! each of them with one cache request (control view, subtree). Field values
//! are read afterwards for plain text fields only; a password field, and
//! anything under one, is never read.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app. What an app embeds from another
//! process (a WebView2 page) is part of its window and is read with it; a
//! window of another app that UI Automation hangs under it is not.
//!
//! Acting never touches the pointer: one pattern is chosen in
//! `uia::plan_act` for the element the engine picked from the last read.

use momodive_core::backend::{Accessibility, AxAction};
use momodive_core::privacy::{AxNode, View, to_frame};
use momodive_core::types::AxElement;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationElement9, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId, UIA_InvokePatternId,
    UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId,
    UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId, UIA_PROPERTY_ID, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BSTR, Interface};

use super::probe;
use crate::uia::{self, Patterns, Props, UiaAct, property};

// The pure module's ids are the SDK's: checked when this compiles.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
    assert!(UIA_NativeWindowHandlePropertyId.0 == property::NATIVE_WINDOW_HANDLE);
    assert!(UIA_IsDialogPropertyId.0 == property::IS_DIALOG);
};

/// Bounds of one read, so a huge app cannot stall the engine.
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 60;

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("UI Automation: {what}: {e}")
}

pub struct WinAx {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `AxNode::handle`.
    store: Vec<IUIAutomationElement>,
}

/// One read in progress.
struct Reader<'a> {
    view: &'a View,
    ids: Vec<i64>,
    frame: [u32; 2],
    store: &'a mut Vec<IUIAutomationElement>,
    /// The view's windows read so far. UI Automation hangs a dialog under the
    /// window that owns it, so it may come up twice.
    read: Vec<usize>,
}

impl Reader<'_> {
    /// One cached element and what is under it. None: not to be read.
    fn node(&mut self, e: &IUIAutomationElement, parent: usize, depth: usize) -> Option<AxNode> {
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let mut layer = parent;
            let hwnd = e.CachedNativeWindowHandle().map(|h| h.0 as i64).unwrap_or(0);
            if hwnd != 0 {
                layer = uia::window_layer(hwnd, probe::root_of(hwnd), &self.ids, parent)?;
                if self.ids[layer] == hwnd {
                    if self.read.contains(&layer) {
                        return None;
                    }
                    self.read.push(layer);
                }
            }
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let mut props = Props {
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                value: None,
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password,
                is_dialog: e
                    .cast::<IUIAutomationElement9>()
                    .and_then(|e| e.CachedIsDialog())
                    .is_ok_and(|b| b.as_bool()),
            };
            if uia::reads_value(control_type, is_password)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(v) = p.CurrentValue()
            {
                props.value = Some(uia::clip_value(&v.to_string()));
            }
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let screen = [
                r.left as f64,
                r.top as f64,
                (r.right - r.left) as f64,
                (r.bottom - r.top) as f64,
            ];
            let secondary = layer != parent || (depth == 0 && self.ids[layer] != self.view.target.window);
            let handle = self.store.len();
            self.store.push(e.clone());
            let mut node = uia::node(
                &props,
                to_frame(screen, self.view.region, self.frame),
                layer,
                handle,
                secondary,
            );
            if !is_password
                && depth < MAX_DEPTH
                && let Ok(children) = e.GetCachedChildren()
            {
                for i in 0..children.Length().unwrap_or(0) {
                    if self.store.len() >= MAX_NODES {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i) {
                        node.children.extend(self.node(&c, layer, depth + 1));
                    }
                }
            }
            Some(node)
        }
    }
}

impl WinAx {
    pub fn new() -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            // Missing before Windows 10 1809: dialogs are then told by their window.
            let _ = cache.AddProperty(UIA_PROPERTY_ID(property::IS_DIALOG));
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                uia,
                cache,
                store: Vec::new(),
            })
        }
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, view: &View, frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        let process = view.target.process;
        if probe::start_time(process.pid) != Some(process.start_time) {
            return Err("the app has exited".into());
        }
        let mut reader = Reader {
            view,
            ids: view.windows.iter().map(|(id, _)| *id).collect(),
            frame,
            store: &mut self.store,
            read: Vec::new(),
        };
        let mut roots = Vec::new();
        let mut failed = None;
        // The topmost window first: when there are too many elements, the
        // ones on top are the ones to keep.
        for (layer, (id, _)) in view.windows.iter().enumerate() {
            if reader.read.contains(&layer) {
                continue;
            }
            let (pid, root) = probe::owner_of(probe::hwnd(*id as isize));
            if pid != process.pid {
                continue; // the window changed hands since it was listed
            }
            // SAFETY: a window of the target, checked just above.
            match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(e) => roots.extend(reader.node(&e, layer, 0)),
                Err(e) => failed = Some(err("read")(e)),
            }
        }
        match failed {
            Some(e) if roots.is_empty() => Err(e),
            _ => Ok(roots),
        }
    }

    fn act(&mut self, element: &AxElement, action: &AxAction, drive: bool) -> Result<&'static str, String> {
        let live = self
            .store
            .get(element.handle)
            .ok_or("stale_target: the element is gone; observe the window again")?;
        // SAFETY: a live element of the target; a closed one fails harmlessly.
        let secret = unsafe { live.CurrentIsPassword() }.map(|b| b.as_bool()).unwrap_or(true);
        if secret {
            return Err("password fields are never read or filled in by element".into());
        }
        let patterns = Self::patterns(live);
        let mut current = None;
        if matches!(action, AxAction::Insert(_) | AxAction::Replace(_)) && patterns.value {
            // SAFETY: ValuePattern on a live, non-password element.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map_err(err("value"))?;
                if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true) {
                    return Err("the field is read-only".into());
                }
                current = p.CurrentValue().ok().map(|v| v.to_string());
            }
        }
        let act = uia::plan_act(&element.role, patterns, action, current.as_deref(), drive)?;
        // SAFETY: pattern calls on a live element of the target.
        unsafe {
            match &act {
                UiaAct::Invoke => live
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p| p.Invoke()),
                UiaAct::Toggle => live
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .and_then(|p| p.Toggle()),
                UiaAct::Select => live
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .and_then(|p| p.Select()),
                UiaAct::ExpandCollapse => live
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| match p.CurrentExpandCollapseState() {
                        Ok(s) if s == ExpandCollapseState_Expanded => p.Collapse(),
                        _ => p.Expand(),
                    }),
                UiaAct::DefaultAction => live
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.DoDefaultAction()),
                UiaAct::Focus => live.SetFocus(),
                UiaAct::SetValue(v) => live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }
}
