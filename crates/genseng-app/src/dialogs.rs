use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSMenu, NSMenuItem, NSModalResponse, NSOpenPanel, NSSavePanel,
    NSTextField, NSView, NSWindow,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSInteger, NSObject, NSObjectProtocol, NSPoint, NSString};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

thread_local! {
    static TEST_CONFIRM_DECISION: Cell<Option<bool>> = const { Cell::new(None) };
    static TEST_SUPPRESS_INFO: Cell<bool> = const { Cell::new(false) };
    static TEST_SAVE_PATH: RefCell<Option<Option<PathBuf>>> = const { RefCell::new(None) };
}

pub fn set_test_dialog_overrides(
    confirm_decision: Option<bool>,
    save_path: Option<Option<PathBuf>>,
    suppress_info: bool,
) {
    TEST_CONFIRM_DECISION.with(|c| c.set(confirm_decision));
    TEST_SUPPRESS_INFO.with(|c| c.set(suppress_info));
    TEST_SAVE_PATH.with(|c| *c.borrow_mut() = save_path);
}

pub fn confirm_dialog(
    mtm: MainThreadMarker,
    title: &str,
    detail: &str,
    confirm_label: &str,
    cancel_label: &str,
    warning: bool,
) -> bool {
    if let Some(decision) = TEST_CONFIRM_DECISION.with(|c| c.get()) {
        return decision;
    }
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.setAlertStyle(if warning {
        NSAlertStyle::Warning
    } else {
        NSAlertStyle::Informational
    });
    // First added button is response 1000 (default), second is 1001.
    alert.addButtonWithTitle(&NSString::from_str(cancel_label));
    alert.addButtonWithTitle(&NSString::from_str(confirm_label));
    let resp: NSModalResponse = alert.runModal();
    resp == 1001
}

pub fn choice_dialog(
    mtm: MainThreadMarker,
    title: &str,
    detail: &str,
    buttons: &[&str],
) -> usize {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.setAlertStyle(NSAlertStyle::Informational);
    for label in buttons {
        alert.addButtonWithTitle(&NSString::from_str(label));
    }
    let resp: NSModalResponse = alert.runModal();
    usize::try_from(resp - 1000).unwrap_or(0)
}

pub fn info_dialog(mtm: MainThreadMarker, title: &str, detail: &str) {
    if TEST_SUPPRESS_INFO.with(|c| c.get()) {
        return;
    }
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.setAlertStyle(NSAlertStyle::Informational);
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    let _ = alert.runModal();
}

pub fn prompt_text_dialog(
    mtm: MainThreadMarker,
    prompt: &str,
    default_text: &str,
) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(prompt));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(260.0, 24.0)),
    );
    field.setStringValue(&NSString::from_str(default_text));
    let view_ref: &NSView = &field;
    alert.setAccessoryView(Some(view_ref));
    let resp = alert.runModal();
    if resp == 1000 {
        Some(field.stringValue().to_string())
    } else {
        None
    }
}

pub fn choose_pdf_dialog(mtm: MainThreadMarker) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setAllowsMultipleSelection(false);
    panel.setCanChooseDirectories(false);
    panel.setCanChooseFiles(true);
    panel.setTitle(Some(&NSString::from_str("Open PDF")));
    if panel.runModal() == 1 {
        let urls = panel.URLs();
        if urls.len() > 0 {
            return urls
                .objectAtIndex(0)
                .path()
                .map(|p| PathBuf::from(p.to_string()));
        }
    }
    None
}

pub fn save_file_dialog(mtm: MainThreadMarker, default_name: &str) -> Option<PathBuf> {
    if let Some(override_val) = TEST_SAVE_PATH.with(|c| c.borrow().clone()) {
        return override_val;
    }
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(&NSString::from_str(default_name));
    if panel.runModal() == 1 {
        return panel.URL().and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string()));
    }
    None
}

pub fn unique_download_path(dir: &Path, suggested_filename: &str) -> PathBuf {
    let clean_name = Path::new(suggested_filename)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("download");
    let candidate = dir.join(clean_name);
    if !candidate.exists() {
        return candidate;
    }
    let path_obj = Path::new(clean_name);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path_obj.extension().and_then(|e| e.to_str());
    for idx in 1..1000 {
        let next_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}", uuid::Uuid::new_v4()))
}

#[derive(Default)]
pub struct MenuTargetIvars {
    selected: Cell<Option<isize>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuTargetIvars]
    pub struct PopupMenuTarget;

    unsafe impl NSObjectProtocol for PopupMenuTarget {}

    impl PopupMenuTarget {
        #[unsafe(method(selectMenuItem:))]
        fn select_menu_item(&self, sender: &NSMenuItem) {
            self.ivars().selected.set(Some(sender.tag()));
        }
    }
);

impl PopupMenuTarget {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuTargetIvars::default());
        unsafe { msg_send![super(this), init] }
    }
}

pub enum PopupSpec {
    Separator,
    Item {
        tag: isize,
        label: String,
        enabled: bool,
        checked: bool,
    },
    Submenu {
        label: String,
        items: Vec<PopupSpec>,
    },
}

fn populate_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    target: &PopupMenuTarget,
    specs: &[PopupSpec],
) {
    let target_obj: &AnyObject = target;
    for spec in specs {
        match spec {
            PopupSpec::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            PopupSpec::Item {
                tag,
                label,
                enabled,
                checked,
            } => {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(label),
                        if *enabled {
                            Some(sel!(selectMenuItem:))
                        } else {
                            None
                        },
                        &NSString::from_str(""),
                    )
                };
                item.setTag(*tag as NSInteger);
                item.setEnabled(*enabled);
                item.setState(if *checked { 1 } else { 0 });
                if *enabled {
                    unsafe { item.setTarget(Some(target_obj)) };
                }
                menu.addItem(&item);
            }
            PopupSpec::Submenu { label, items } => {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(label),
                        None,
                        &NSString::from_str(""),
                    )
                };
                let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(label));
                sub.setAutoenablesItems(false);
                populate_menu(mtm, &sub, target, items);
                item.setSubmenu(Some(&sub));
                menu.addItem(&item);
            }
        }
    }
}

pub fn show_popup_menu(
    mtm: MainThreadMarker,
    window: &NSWindow,
    specs: &[PopupSpec],
) -> Option<isize> {
    let target = PopupMenuTarget::new(mtm);
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    populate_menu(mtm, &menu, &target, specs);

    let loc_in_win = window.mouseLocationOutsideOfEventStream();
    let Some(content_view) = window.contentView() else {
        return None;
    };
    let pt = NSPoint::new(loc_in_win.x, loc_in_win.y);
    let _ = menu.popUpMenuPositioningItem_atLocation_inView(None, pt, Some(&content_view));
    target.ivars().selected.get()
}
