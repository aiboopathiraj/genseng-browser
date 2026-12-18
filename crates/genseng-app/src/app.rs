use crate::agent::{AgentWorkspaceController, pump_until};
use crate::assets::{CHROME_URL, DOWNLOADS_UI_URL, HOME_UI_URL, resolve_ui_asset};
use crate::dialogs::{
    PopupSpec, choose_pdf_dialog, confirm_dialog, info_dialog, prompt_text_dialog, save_file_dialog,
    show_popup_menu, unique_download_path,
};
use crate::macos::{
    SingleInstanceLock, all_screen_work_areas, apply_appearance, downloads_dir, focus_current_app,
    is_default_browser, open_external_url, open_path_with_default_app, os_version_string,
    request_default_browser, resident_memory_mib, reveal_in_finder, user_data_dir,
};
use genseng_capture::CompatibilityCapture;
use genseng_core::{
    DownloadsModel, OpenRequest, OpenRequestQueue, PermissionGrants, QuitGuard, TabModel,
    WorkspaceModel,
};
use genseng_engine::{
    EngineCallbacks, EngineViewOptions, EngineWebView, MediaKind, NavigationActionInfo,
    NavigationDecision, ResponseActionInfo, SchemeAsset, SessionKind, WindowFeatureHints,
    cancel_download, clear_website_data, create_data_store, download_progress, eval_page_js_on,
    find_in_webview, get_store_cookies, load_url_on, print_webview, set_webview_frame,
};
use genseng_policy::{
    HOME_URL, OpeningTarget, PdfAllowlist, can_navigate, https_origin, is_pdf_file_url,
    is_risky_download, is_web_url, opening_target, address_url,
};
use genseng_state::{
    BrowserSettingsPatch, BrowserSettingsStore, DownloadState, HistoryStore,
    StabilityEvent, StabilityLog, WindowBoundsState, now_epoch_ms, restore_groups, restore_tabs,
    restore_window_bounds, write_json_private,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor,
    NSEventModifierFlags, NSMenu, NSMenuItem, NSWindow, NSWindowDelegate,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSObject, NSObjectProtocol, NSSize, NSString, NSURL,
};
use objc2_web_kit::{WKDownload, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone)]
enum ViewRole {
    Chrome { window_id: String },
    Tab { window_id: String, tab_id: u64 },
    Popup { window_id: String, view_id: u64 },
    Document { doc_url: String },
    Downloads { window_id: String },
}

struct ChildWindow {
    window: Retained<NSWindow>,
    webview: EngineWebView,
    _win_delegate: Retained<WorkspaceWindowDelegate>,
}

struct DownloadsWindow {
    window: Retained<NSWindow>,
    webview: EngineWebView,
    _win_delegate: Retained<WorkspaceWindowDelegate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownloadStopIntent {
    Pause,
    Cancel,
}

struct ActiveDownload {
    download: Retained<WKDownload>,
    owner_view_id: u64,
    window_id: String,
    record_id: String,
    dest_path: PathBuf,
    resume_data: Option<Vec<u8>>,
    stop_intent: Option<DownloadStopIntent>,
}

struct PausedDownload {
    owner_view_id: u64,
    window_id: String,
    dest_path: PathBuf,
    resume_data: Vec<u8>,
}

struct Workspace {
    model: WorkspaceModel,
    window: Retained<NSWindow>,
    _win_delegate: Retained<WorkspaceWindowDelegate>,
    chrome_view: EngineWebView,
    tab_views: HashMap<u64, EngineWebView>,
    popups: HashMap<u64, ChildWindow>,
    docs: HashMap<u64, ChildWindow>,
    downloads_panel: Option<DownloadsWindow>,
    pdf_allowlist: PdfAllowlist,
    permission_grants: PermissionGrants,
    capture: CompatibilityCapture,
    data_store: Retained<WKWebsiteDataStore>,
    browser_state_path: Option<PathBuf>,
    window_state_path: Option<PathBuf>,
    closing_workspace: bool,
}

impl Workspace {
    fn layout(&self) {
        let Some(content) = self.window.contentView() else {
            return;
        };
        let bounds = content.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        self.chrome_view.set_frame(0.0, 0.0, w, h);

        let left = if self.model.sidebar_open { 220.0 } else { 0.0 };
        let top = if self.model.settings_open {
            430.0
        } else if self.model.history_open {
            300.0
        } else {
            82.0
        };
        if let Some(active_id) = self.model.active
            && let Some(view) = self.tab_views.get(&active_id)
        {
            view.set_frame(left, 0.0, (w - left).max(0.0), (h - top).max(0.0));
        }
    }

    fn save_browser_state(&mut self) {
        let Some(path) = &self.browser_state_path else {
            return;
        };
        let state = self.model.to_state_file();
        if write_json_private(path, &state).is_err() {
            self.model.message = "Could not save browser state.".to_string();
        }
    }

    fn save_window_bounds(&self) {
        let Some(path) = &self.window_state_path else {
            return;
        };
        if self.window.isMiniaturized() {
            return;
        }
        let frame = self.window.frame();
        let state = WindowBoundsState {
            x: frame.origin.x.round() as i32,
            y: frame.origin.y.round() as i32,
            width: frame.size.width.round() as i32,
            height: frame.size.height.round() as i32,
            maximized: self.window.isZoomed(),
            min_width: 760,
            min_height: 500,
        };
        let _ = write_json_private(path, &state);
    }
}

pub struct SharedAppState {
    user_data_dir: PathBuf,
    settings: BrowserSettingsStore,
    shared_history: HistoryStore,
    shared_bookmarks: Vec<genseng_state::Bookmark>,
    shared_downloads: DownloadsModel,
    stability: StabilityLog,
    default_store: Retained<WKWebsiteDataStore>,
    workspaces: HashMap<String, Workspace>,
    primary_window_id: String,
    view_roles: HashMap<u64, ViewRole>,
    active_downloads: HashMap<u64, ActiveDownload>,
    download_by_record: HashMap<String, u64>,
    paused_downloads: HashMap<String, PausedDownload>,
    open_queue: OpenRequestQueue,
    quit_guard: QuitGuard,
    next_view_id: u64,
    agent_enabled: bool,
    downloads_dir_override: Option<PathBuf>,
    test_shell_ops: Option<Vec<(String, PathBuf)>>,
}

#[derive(Clone)]
struct WinDelegateIvars {
    on_resize: Rc<dyn Fn()>,
    on_move: Rc<dyn Fn()>,
    on_should_close: Rc<dyn Fn() -> bool>,
    on_will_close: Rc<dyn Fn()>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WinDelegateIvars]
    struct WorkspaceWindowDelegate;

    unsafe impl NSObjectProtocol for WorkspaceWindowDelegate {}

    unsafe impl NSWindowDelegate for WorkspaceWindowDelegate {
        #[unsafe(method(windowDidResize:))]
        unsafe fn window_did_resize(&self, _notification: &NSNotification) {
            (self.ivars().on_resize)();
        }

        #[unsafe(method(windowDidMove:))]
        unsafe fn window_did_move(&self, _notification: &NSNotification) {
            (self.ivars().on_move)();
        }

        #[unsafe(method(windowShouldClose:))]
        unsafe fn window_should_close(&self, _sender: &NSWindow) -> bool {
            (self.ivars().on_should_close)()
        }

        #[unsafe(method(windowWillClose:))]
        unsafe fn window_will_close(&self, _notification: &NSNotification) {
            (self.ivars().on_will_close)();
        }
    }
);

impl WorkspaceWindowDelegate {
    fn new(
        mtm: MainThreadMarker,
        on_resize: Rc<dyn Fn()>,
        on_move: Rc<dyn Fn()>,
        on_should_close: Rc<dyn Fn() -> bool>,
        on_will_close: Rc<dyn Fn()>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WinDelegateIvars {
            on_resize,
            on_move,
            on_should_close,
            on_will_close,
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct AppDelegateIvars {
    controller: Rc<GensengController>,
    menu_actions: Rc<RefCell<HashMap<isize, &'static str>>>,
    launch_args: Vec<String>,
    on_ready_hook: RefCell<Option<Box<dyn FnOnce(MainThreadMarker, Rc<GensengController>)>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppDelegateIvars]
    pub struct GensengAppDelegate;

    unsafe impl NSObjectProtocol for GensengAppDelegate {}

    impl GensengAppDelegate {
        #[unsafe(method(handleMenuAction:))]
        fn handle_menu_action(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            let action = self.ivars().menu_actions.borrow().get(&tag).copied();
            if let Some(act) = action {
                let mtm = MainThreadMarker::new().expect("main thread");
                self.ivars().controller.handle_menu_action(mtm, act);
            }
        }
    }

    unsafe impl NSApplicationDelegate for GensengAppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        unsafe fn application_did_finish_launching(&self, _notification: &NSNotification) {
            let mtm = MainThreadMarker::new().expect("main thread");
            self.ivars()
                .controller
                .on_app_ready(mtm, &self.ivars().launch_args);
            if let Some(hook) = self.ivars().on_ready_hook.borrow_mut().take() {
                let ctrl = Rc::clone(&self.ivars().controller);
                let slot = Rc::new(RefCell::new(Some(hook)));
                let block = block2::RcBlock::new(move || {
                    if let (Some(m), Some(f)) = (MainThreadMarker::new(), slot.borrow_mut().take()) {
                        f(m, Rc::clone(&ctrl));
                    }
                });
                let rl = objc2_foundation::NSRunLoop::mainRunLoop();
                unsafe { rl.performBlock(&block) };
            }
        }

        #[unsafe(method(applicationShouldTerminate:))]
        unsafe fn application_should_terminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            let mtm = MainThreadMarker::new().expect("main thread");
            if self.ivars().controller.request_quit(mtm) {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        #[unsafe(method(application:openURLs:))]
        unsafe fn application_open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            let mtm = MainThreadMarker::new().expect("main thread");
            for i in 0..urls.len() {
                let u = urls.objectAtIndex(i);
                if let Some(s) = u.absoluteString() {
                    let text = s.to_string();
                    if u.isFileURL() {
                        if let Some(p) = u.path() {
                            self.ivars()
                                .controller
                                .enqueue_open_file(mtm, Path::new(&p.to_string()));
                        }
                    } else {
                        self.ivars().controller.enqueue_open_url(mtm, &text);
                    }
                }
            }
        }

        #[unsafe(method(application:openFiles:))]
        unsafe fn application_open_files(
            &self,
            _sender: &NSApplication,
            filenames: &NSArray<NSString>,
        ) {
            let mtm = MainThreadMarker::new().expect("main thread");
            for i in 0..filenames.len() {
                let f = filenames.objectAtIndex(i).to_string();
                self.ivars().controller.enqueue_open_file(mtm, Path::new(&f));
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        unsafe fn application_should_terminate_after_last_window_closed(
            &self,
            _sender: &NSApplication,
        ) -> bool {
            true
        }
    }
);

pub struct GensengController {
    state: RefCell<SharedAppState>,
    agent: RefCell<Option<Rc<AgentWorkspaceController>>>,
    metrics_busy: Cell<bool>,
}

impl GensengController {
    pub fn new(mtm: MainThreadMarker, user_data_dir: PathBuf) -> Rc<Self> {
        let settings = BrowserSettingsStore::load(user_data_dir.join("settings.json"));
        apply_appearance(mtm, settings.value.appearance);
        let shared_history = HistoryStore::load(Some(user_data_dir.join("history.json")));
        let shared_downloads = DownloadsModel::load(Some(user_data_dir.join("downloads.json")));
        let stability = StabilityLog::load(Some(user_data_dir.join("stability-events.json")));
        let default_store = create_data_store(mtm, SessionKind::PersistentDefault);
        let primary_id = Uuid::new_v4().to_string();

        let ctrl = Rc::new(Self {
            state: RefCell::new(SharedAppState {
                user_data_dir: user_data_dir.clone(),
                settings,
                shared_history,
                shared_bookmarks: Vec::new(),
                shared_downloads,
                stability,
                default_store,
                workspaces: HashMap::new(),
                primary_window_id: primary_id,
                view_roles: HashMap::new(),
                active_downloads: HashMap::new(),
                download_by_record: HashMap::new(),
                paused_downloads: HashMap::new(),
                open_queue: OpenRequestQueue::default(),
                quit_guard: QuitGuard::default(),
                next_view_id: 1,
                agent_enabled: false,
                downloads_dir_override: None,
                test_shell_ops: None,
            }),
            agent: RefCell::new(None),
            metrics_busy: Cell::new(false),
        });

        let ctrl_for_agent = Rc::clone(&ctrl);
        let agent = Rc::new(AgentWorkspaceController::new(
            user_data_dir,
            Rc::new(move || {
                let enabled = ctrl_for_agent
                    .agent
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| a.enabled());
                ctrl_for_agent.state.borrow_mut().agent_enabled = enabled;
                if let Some(mtm_now) = MainThreadMarker::new() {
                    ctrl_for_agent.notify_all(mtm_now);
                }
            }),
        ));
        *ctrl.agent.borrow_mut() = Some(agent);
        ctrl
    }

    fn alloc_view_id(&self) -> u64 {
        let mut s = self.state.borrow_mut();
        let id = s.next_view_id;
        s.next_view_id += 1;
        id
    }

    fn downloads_dir_for(&self) -> PathBuf {
        self.state
            .borrow()
            .downloads_dir_override
            .clone()
            .unwrap_or_else(downloads_dir)
    }

    pub fn on_app_ready(self: &Rc<Self>, mtm: MainThreadMarker, launch_args: &[String]) {
        let primary_id = self.state.borrow().primary_window_id.clone();
        self.create_workspace(mtm, primary_id.clone(), false, false);

        let restore_session = self.state.borrow().settings.value.restore_session;
        let user_data = self.state.borrow().user_data_dir.clone();
        if restore_session && let Ok(entries) = fs::read_dir(&user_data) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(rest) = name.strip_prefix("browser-window-")
                    && let Some(win_id) = rest.strip_suffix(".json")
                    && win_id.len() == 36
                {
                    self.create_workspace(mtm, win_id.to_string(), false, true);
                }
            }
        }

        for arg in launch_args {
            if !arg.starts_with("--genseng-") {
                let mut st = self.state.borrow_mut();
                if !st.open_queue.enqueue_url(arg) {
                    let _ = st.open_queue.enqueue_file(Path::new(arg));
                }
            }
        }
        {
            let mut st = self.state.borrow_mut();
            st.open_queue.ready = true;
        }
        self.flush_open_queue(mtm);
    }

    pub fn enqueue_open_url(self: &Rc<Self>, mtm: MainThreadMarker, url: &str) {
        self.state.borrow_mut().open_queue.enqueue_url(url);
        self.flush_open_queue(mtm);
    }

    pub fn enqueue_open_file(self: &Rc<Self>, mtm: MainThreadMarker, path: &Path) {
        self.state.borrow_mut().open_queue.enqueue_file(path);
        self.flush_open_queue(mtm);
    }

    fn flush_open_queue(self: &Rc<Self>, mtm: MainThreadMarker) {
        let requests = self.state.borrow_mut().open_queue.drain_ready();
        if requests.is_empty() {
            return;
        }
        let target_win = self.primary_or_first_window_id();
        let Some(win_id) = target_win else {
            return;
        };
        for req in requests {
            match req {
                OpenRequest::Url(url) => {
                    self.new_tab_in_workspace(mtm, &win_id, &url, false);
                }
                OpenRequest::Pdf(path) => {
                    let _ = self.open_local_pdf(mtm, &win_id, &path.to_string_lossy());
                }
                OpenRequest::Html(path) => {
                    self.open_local_html(mtm, &win_id, &path);
                }
            }
            let win_opt = self
                .state
                .borrow()
                .workspaces
                .get(&win_id)
                .map(|ws| ws.window.clone());
            if let Some(win) = win_opt {
                win.makeKeyAndOrderFront(None);
            }
            focus_current_app();
        }
    }

    fn primary_or_first_window_id(&self) -> Option<String> {
        let st = self.state.borrow();
        if st.workspaces.contains_key(&st.primary_window_id) {
            Some(st.primary_window_id.clone())
        } else {
            st.workspaces.keys().next().cloned()
        }
    }

    fn focused_window_id(&self, mtm: MainThreadMarker) -> Option<String> {
        let app = NSApplication::sharedApplication(mtm);
        if let Some(key) = app.keyWindow() {
            let key_ptr = Retained::as_ptr(&key) as usize;
            let st = self.state.borrow();
            for (wid, ws) in &st.workspaces {
                if Retained::as_ptr(&ws.window) as usize == key_ptr {
                    return Some(wid.clone());
                }
                if let Some(dl) = &ws.downloads_panel
                    && Retained::as_ptr(&dl.window) as usize == key_ptr
                {
                    return Some(wid.clone());
                }
                if ws
                    .popups
                    .values()
                    .any(|p| Retained::as_ptr(&p.window) as usize == key_ptr)
                {
                    return Some(wid.clone());
                }
            }
        }
        self.primary_or_first_window_id()
    }

    pub fn create_workspace(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: String,
        private_mode: bool,
        secondary: bool,
    ) {
        let (user_data, data_store, restore_session) = {
            let st = self.state.borrow();
            let store = if private_mode {
                create_data_store(mtm, SessionKind::PrivateEphemeral)
            } else {
                st.default_store.clone()
            };
            (
                st.user_data_dir.clone(),
                store,
                st.settings.value.restore_session,
            )
        };

        let browser_state_path = if private_mode {
            None
        } else if secondary {
            Some(user_data.join(format!("browser-window-{window_id}.json")))
        } else {
            Some(user_data.join("browser-state.json"))
        };
        let window_state_path = if private_mode {
            None
        } else if secondary {
            Some(user_data.join(format!("window-{window_id}.json")))
        } else {
            Some(user_data.join("window-state.json"))
        };

        let (primary_screen, all_screens) = all_screen_work_areas(mtm);
        let bounds = restore_window_bounds(
            window_state_path.as_deref(),
            primary_screen,
            &all_screens,
        );

        let rect = CGRect::new(
            CGPoint::new(bounds.x as f64, bounds.y as f64),
            CGSize::new(bounds.width as f64, bounds.height as f64),
        );
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str(if private_mode {
            "Genseng — Private Browsing"
        } else {
            "Genseng Browser"
        }));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setMinSize(NSSize::new(bounds.min_width as f64, bounds.min_height as f64));
        unsafe { window.setReleasedWhenClosed(false) };
        let bg = NSColor::colorWithSRGBRed_green_blue_alpha(0.95, 0.95, 0.94, 1.0);
        window.setBackgroundColor(Some(&bg));

        let wid_resize = window_id.clone();
        let ctrl_resize = Rc::clone(self);
        let wid_move = window_id.clone();
        let ctrl_move = Rc::clone(self);
        let wid_should = window_id.clone();
        let ctrl_should = Rc::clone(self);
        let wid_will = window_id.clone();
        let ctrl_will = Rc::clone(self);

        let win_delegate = WorkspaceWindowDelegate::new(
            mtm,
            Rc::new(move || {
                if let Ok(st) = ctrl_resize.state.try_borrow()
                    && let Some(ws) = st.workspaces.get(&wid_resize)
                {
                    ws.layout();
                    ws.save_window_bounds();
                }
            }),
            Rc::new(move || {
                if let Ok(st) = ctrl_move.state.try_borrow()
                    && let Some(ws) = st.workspaces.get(&wid_move)
                {
                    ws.save_window_bounds();
                }
            }),
            Rc::new(move || {
                let Some(mtm_now) = MainThreadMarker::new() else {
                    return true;
                };
                ctrl_should.on_window_should_close(mtm_now, &wid_should)
            }),
            Rc::new(move || {
                if let Some(mtm_now) = MainThreadMarker::new() {
                    ctrl_will.on_window_will_close(mtm_now, &wid_will);
                }
            }),
        );
        window.setDelegate(Some(ProtocolObject::from_ref(&*win_delegate)));

        let chrome_view_id = self.alloc_view_id();
        let callbacks = Rc::new(WorkspaceCallbacks {
            controller: Rc::clone(self),
        });
        let chrome_view = EngineWebView::new(
            mtm,
            chrome_view_id,
            if private_mode {
                SessionKind::PrivateEphemeral
            } else {
                SessionKind::PersistentDefault
            },
            &data_store,
            callbacks,
            EngineViewOptions {
                register_ui_scheme: true,
                register_chrome_bridge: true,
                install_meta_hooks: false,
            },
        );

        if let Some(content) = window.contentView() {
            let content_bounds = content.bounds();
            chrome_view.set_frame(0.0, 0.0, content_bounds.size.width, content_bounds.size.height);
            chrome_view.webview.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content.addSubview(&chrome_view.webview);
        }

        let mut model = WorkspaceModel::new(window_id.clone(), private_mode, secondary);
        let mut pdf_allowlist = PdfAllowlist::default();

        if let Some(state_file) = &browser_state_path
            && let Ok(raw) = fs::read_to_string(state_file)
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if !secondary {
                let bms = parsed
                    .get("bookmarks")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let url = item.get("url")?.as_str()?;
                                if !is_web_url(url) {
                                    return None;
                                }
                                let title = item
                                    .get("title")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or(url);
                                Some(genseng_state::Bookmark {
                                    url: url.to_string(),
                                    title: title.to_string(),
                                })
                            })
                            .take(1000)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.state.borrow_mut().shared_bookmarks = bms;
            }
            if let Some(eco) = parsed.get("economy").and_then(|v| v.as_bool()) {
                model.economy = eco;
            }
            if let Some(arr) = parsed.get("groups").and_then(|v| v.as_array()) {
                model.groups = restore_groups(arr);
            }
            if let Some(ag) = parsed.get("activeGroup").and_then(|v| v.as_str())
                && model.groups.iter().any(|g| g.id == ag)
            {
                model.active_group = ag.to_string();
            }
            model.sidebar_open = parsed
                .get("sidebarOpen")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if restore_session && let Some(tab_arr) = parsed.get("tabs").and_then(|v| v.as_array()) {
                let candidates = restore_tabs(tab_arr);
                for cand in candidates {
                    let mut final_url = cand.url;
                    if is_pdf_file_url(&final_url) {
                        match pdf_allowlist.authorize(&final_url) {
                            Ok(u) => final_url = u,
                            Err(_) => {
                                model.message = "A saved PDF is unavailable. Open it again from File > Open PDF.".to_string();
                                continue;
                            }
                        }
                    }
                    model.serial += 1;
                    let tid = model.serial;
                    let gid = if model.groups.iter().any(|g| g.id == cand.group_id) {
                        cand.group_id
                    } else {
                        "default".to_string()
                    };
                    let mut tab = TabModel::new(tid, final_url, gid);
                    tab.title = cand.title;
                    tab.pinned = cand.pinned;
                    tab.favicon = cand.favicon;
                    model.tabs.push(tab);
                }
                if !model.tabs.is_empty() {
                    let idx = parsed
                        .get("active")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                        .clamp(0, (model.tabs.len() - 1) as i64) as usize;
                    let active_id = model.tabs[idx].id;
                    model.select_tab(active_id);
                }
            }
        }

        if !private_mode {
            model.bookmarks = self.state.borrow().shared_bookmarks.clone();
        }
        if model.tabs.is_empty() {
            model.new_tab(HOME_URL, false);
        }

        let ws = Workspace {
            model,
            window: window.clone(),
            _win_delegate: win_delegate,
            chrome_view,
            tab_views: HashMap::new(),
            popups: HashMap::new(),
            docs: HashMap::new(),
            downloads_panel: None,
            pdf_allowlist,
            permission_grants: PermissionGrants::default(),
            capture: CompatibilityCapture::default(),
            data_store,
            browser_state_path,
            window_state_path,
            closing_workspace: false,
        };

        {
            let mut st = self.state.borrow_mut();
            st.view_roles.insert(
                chrome_view_id,
                ViewRole::Chrome {
                    window_id: window_id.clone(),
                },
            );
            st.workspaces.insert(window_id.clone(), ws);
        }

        let chrome_wv = {
            let st = self.state.borrow();
            st.workspaces
                .get(&window_id)
                .map(|ws| ws.chrome_view.webview.clone())
        };
        if let Some(wv) = chrome_wv {
            load_url_on(&wv, CHROME_URL);
        }
        if bounds.maximized {
            window.zoom(None);
        }
        window.makeKeyAndOrderFront(None);

        let active_id_opt = self
            .state
            .borrow()
            .workspaces
            .get(&window_id)
            .and_then(|w| w.model.active);
        if let Some(active_id) = active_id_opt {
            self.ensure_tab_attached(mtm, &window_id, active_id);
        }
        self.notify_workspace(mtm, &window_id);
    }

    fn ensure_tab_attached(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str, tab_id: u64) {
        let needs_create = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let Some(tab) = ws.model.tab(tab_id) else {
                return;
            };
            (!ws.tab_views.contains_key(&tab_id)).then(|| (tab.url.clone(), tab.muted, ws.model.private_mode, ws.data_store.clone()))
        };

        if let Some((target_url, muted, private_mode, store)) = needs_create {
            let view_id = self.alloc_view_id();
            let callbacks = Rc::new(WorkspaceCallbacks {
                controller: Rc::clone(self),
            });
            let engine_view = EngineWebView::new(
                mtm,
                view_id,
                if private_mode {
                    SessionKind::PrivateEphemeral
                } else {
                    SessionKind::PersistentDefault
                },
                &store,
                callbacks,
                EngineViewOptions {
                    register_ui_scheme: true,
                    register_chrome_bridge: false,
                    install_meta_hooks: true,
                },
            );
            if muted {
                engine_view.set_muted(true);
            }

            {
                let mut st = self.state.borrow_mut();
                st.view_roles.insert(
                    view_id,
                    ViewRole::Tab {
                        window_id: window_id.to_string(),
                        tab_id,
                    },
                );
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    if let Some(tab) = ws.model.tab_mut(tab_id) {
                        tab.live = true;
                    }
                    ws.tab_views.insert(tab_id, engine_view);
                }
            }

            let created_wv = self
                .state
                .borrow()
                .workspaces
                .get(window_id)
                .and_then(|ws| ws.tab_views.get(&tab_id).map(|v| v.webview.clone()));
            if let Some(wv) = created_wv {
                if target_url == HOME_URL {
                    load_url_on(&wv, HOME_UI_URL);
                } else {
                    load_url_on(&wv, &target_url);
                }
            }
        }

        // Attach active tab view and hide non-active views inside contentView.
        let attach_plan = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let Some(content) = ws.window.contentView() else {
                return;
            };
            let bounds = content.bounds();
            let left = if ws.model.sidebar_open { 220.0 } else { 0.0 };
            let top = if ws.model.settings_open {
                430.0
            } else if ws.model.history_open {
                300.0
            } else {
                82.0
            };
            let views: Vec<(u64, Retained<WKWebView>)> = ws
                .tab_views
                .iter()
                .map(|(tid, v)| (*tid, v.webview.clone()))
                .collect();
            (
                ws.model.active,
                ws.window.clone(),
                content,
                ws.chrome_view.webview.clone(),
                bounds.size.width,
                bounds.size.height,
                left,
                top,
                views,
            )
        };
        let (active_id, win_clone, content, chrome_wv, w, h, left, top, views) = attach_plan;
        set_webview_frame(&chrome_wv, 0.0, 0.0, w, h);
        for (tid, wv) in views {
            if Some(tid) == active_id {
                if unsafe { wv.superview() }.is_none() {
                    content.addSubview(&wv);
                }
                wv.setHidden(false);
                set_webview_frame(&wv, left, 0.0, (w - left).max(0.0), (h - top).max(0.0));
                win_clone.makeFirstResponder(Some(&wv));
            } else {
                wv.setHidden(true);
            }
        }
    }

    fn select_tab(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str, tab_id: u64) {
        let changed = {
            let mut st = self.state.borrow_mut();
            let Some(ws) = st.workspaces.get_mut(window_id) else {
                return;
            };
            ws.model.select_tab(tab_id)
        };
        if !changed {
            self.notify_workspace(mtm, window_id);
            return;
        }
        self.ensure_tab_attached(mtm, window_id, tab_id);
        self.enforce_economy_budget(mtm, window_id);
        {
            let mut st = self.state.borrow_mut();
            if let Some(ws) = st.workspaces.get_mut(window_id) {
                ws.save_browser_state();
            }
        }
        self.notify_workspace(mtm, window_id);
    }

    fn new_tab_in_workspace(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        raw_url: &str,
        allowed_pdf: bool,
    ) -> Option<u64> {
        let tab_id = {
            let mut st = self.state.borrow_mut();
            let ws = st.workspaces.get_mut(window_id)?;
            ws.model.new_tab(raw_url, allowed_pdf)
        };
        self.ensure_tab_attached(mtm, window_id, tab_id);
        self.enforce_economy_budget(mtm, window_id);
        {
            let mut st = self.state.borrow_mut();
            if let Some(ws) = st.workspaces.get_mut(window_id) {
                ws.save_browser_state();
            }
        }
        self.notify_workspace(mtm, window_id);
        Some(tab_id)
    }

    fn close_tab(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str, tab_id: u64, force: bool) {
        let needs_prompt = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let Some(tab) = ws.model.tab(tab_id) else {
                return;
            };
            if tab.closing && !force {
                return;
            }
            !force && tab.edited
        };
        if needs_prompt
            && !confirm_dialog(
                mtm,
                "Close tab with unsaved changes?",
                "Changes that you made may not be saved.",
                "Leave",
                "Stay",
                true,
            )
        {
            return;
        }
        let (view_opt, view_id_opt) = {
            let mut st = self.state.borrow_mut();
            let Some(ws) = st.workspaces.get_mut(window_id) else {
                return;
            };
            let Some(tab) = ws.model.tab_mut(tab_id) else {
                return;
            };
            if tab.closing && !force {
                return;
            }
            tab.closing = true;
            ws.permission_grants.clear_tab(tab_id);
            let view = ws.tab_views.remove(&tab_id);
            let vid = view.as_ref().map(|v| v.view_id);
            ws.model.finish_close(tab_id);
            ws.save_browser_state();
            (view, vid)
        };
        if let Some(vid) = view_id_opt {
            self.state.borrow_mut().view_roles.remove(&vid);
        }
        if let Some(view) = view_opt {
            view.close_and_detach();
        }
        let next_active = self
            .state
            .borrow()
            .workspaces
            .get(window_id)
            .and_then(|w| w.model.active);
        if let Some(next_id) = next_active {
            self.ensure_tab_attached(mtm, window_id, next_id);
        }
        self.notify_workspace(mtm, window_id);
    }

    fn enforce_economy_budget(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str) {
        let victims = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let dl_model = if ws.model.private_mode {
                DownloadsModel::load(None)
            } else {
                st.shared_downloads.clone()
            };
            ws.model.unload_candidates(&dl_model, !ws.popups.is_empty())
        };
        for tid in victims {
            self.unload_tab(mtm, window_id, tid);
        }
    }

    fn unload_tab(&self, _mtm: MainThreadMarker, window_id: &str, tab_id: u64) -> bool {
        let (view_opt, vid_opt) = {
            let mut st = self.state.borrow_mut();
            let downloads_clone = st.shared_downloads.clone();
            let Some(ws) = st.workspaces.get_mut(window_id) else {
                return false;
            };
            let Some(tab) = ws.model.tab(tab_id) else {
                return false;
            };
            if !ws.model.can_unload(tab, &downloads_clone) {
                return false;
            }
            if let Some(tab_mut) = ws.model.tab_mut(tab_id) {
                tab_mut.live = false;
                tab_mut.loading = false;
                tab_mut.unloading = false;
            }
            ws.permission_grants.clear_tab(tab_id);
            let view = ws.tab_views.remove(&tab_id);
            let vid = view.as_ref().map(|v| v.view_id);
            (view, vid)
        };
        if let Some(vid) = vid_opt {
            self.state.borrow_mut().view_roles.remove(&vid);
        }
        if let Some(view) = view_opt {
            view.close_and_detach();
            true
        } else {
            false
        }
    }

    fn notify_workspace(&self, _mtm: MainThreadMarker, window_id: &str) {
        let (chrome_js, downloads_js) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let history_slice: &[genseng_state::HistoryRecord] = if ws.model.private_mode {
                &[]
            } else {
                &st.shared_history.records
            };
            let downloads = if ws.model.private_mode {
                DownloadsModel::load(None)
            } else {
                st.shared_downloads.clone()
            };
            let snap = ws.model.chrome_snapshot(
                &st.settings.value,
                history_slice,
                &downloads,
                ws.capture.is_active(now_epoch_ms()),
                st.agent_enabled,
            );
            let json_str = serde_json::to_string(&snap)
                .unwrap_or_else(|_| "{}".to_string())
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            let chrome_script = format!("window.__gensengEmit?.('state', {json_str});");

            let dl_script = if ws.downloads_panel.is_some() {
                let dl_json = serde_json::to_string(&downloads.snapshot())
                    .unwrap_or_else(|_| "[]".to_string())
                    .replace('\u{2028}', "\\u2028")
                    .replace('\u{2029}', "\\u2029");
                Some(format!("window.__gensengDownloadsEmit?.({dl_json});"))
            } else {
                None
            };
            (chrome_script, dl_script)
        };

        let wvs = {
            let st = self.state.borrow();
            st.workspaces.get(window_id).map(|ws| {
                (
                    ws.chrome_view.webview.clone(),
                    ws.downloads_panel.as_ref().map(|d| d.webview.webview.clone()),
                )
            })
        };
        if let Some((chrome_wv, dl_wv_opt)) = wvs {
            eval_page_js_on(&chrome_wv, &chrome_js, |_| {});
            if let (Some(dl_wv), Some(script)) = (dl_wv_opt, downloads_js) {
                eval_page_js_on(&dl_wv, &script, |_| {});
            }
        }
    }

    fn notify_all(&self, mtm: MainThreadMarker) {
        let ids: Vec<String> = self.state.borrow().workspaces.keys().cloned().collect();
        for wid in ids {
            self.notify_workspace(mtm, &wid);
        }
    }

    fn open_local_pdf(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        input: &str,
    ) -> Result<(), String> {
        let (busy, authorized_url) = {
            let mut st = self.state.borrow_mut();
            let Some(ws) = st.workspaces.get_mut(window_id) else {
                return Err("Window unavailable".to_string());
            };
            if ws.model.privacy_busy || ws.model.quitting {
                return Err("Genseng is busy. Try opening the PDF again.".to_string());
            }
            let url = ws.pdf_allowlist.authorize(input).map_err(|e| e.to_string())?;
            (false, url)
        };
        let _ = busy;
        if let Some(tab_id) = self.new_tab_in_workspace(mtm, window_id, &authorized_url, true) {
            let file_name = url::Url::parse(&authorized_url)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "Document.pdf".to_string());
            let win_opt = {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    if let Some(tab) = ws.model.tab_mut(tab_id) {
                        tab.title = file_name;
                    }
                    Some(ws.window.clone())
                } else {
                    None
                }
            };
            if let Some(win) = win_opt {
                win.makeKeyAndOrderFront(None);
            }
            self.notify_workspace(mtm, window_id);
        }
        Ok(())
    }

    fn open_local_html(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str, file: &Path) {
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !file.is_absolute() || !matches!(ext.as_str(), "html" | "htm" | "xhtml") {
            return;
        }
        if !file.is_file() {
            return;
        }
        let Ok(file_url) = url::Url::from_file_path(file) else {
            return;
        };
        let doc_url = file_url.to_string();
        let view_id = self.alloc_view_id();
        let store = create_data_store(mtm, SessionKind::IsolatedNoJs);
        let callbacks = Rc::new(WorkspaceCallbacks {
            controller: Rc::clone(self),
        });
        let webview = EngineWebView::new(
            mtm,
            view_id,
            SessionKind::IsolatedNoJs,
            &store,
            callbacks,
            EngineViewOptions {
                register_ui_scheme: false,
                register_chrome_bridge: false,
                install_meta_hooks: false,
            },
        );

        let rect = CGRect::new(CGPoint::new(160.0, 120.0), CGSize::new(1000.0, 760.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        let title = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "HTML Document".to_string());
        window.setTitle(&NSString::from_str(&title));
        unsafe { window.setReleasedWhenClosed(false) };

        let ctrl_close = Rc::clone(self);
        let wid_close = window_id.to_string();
        let win_delegate = WorkspaceWindowDelegate::new(
            mtm,
            Rc::new(|| {}),
            Rc::new(|| {}),
            Rc::new(|| true),
            Rc::new(move || {
                let doc_opt = {
                    let mut st = ctrl_close.state.borrow_mut();
                    st.view_roles.remove(&view_id);
                    st.workspaces
                        .get_mut(&wid_close)
                        .and_then(|ws| ws.docs.remove(&view_id))
                };
                if let Some(doc) = doc_opt {
                    doc.webview.close_and_detach();
                }
            }),
        );
        window.setDelegate(Some(ProtocolObject::from_ref(&*win_delegate)));
        if let Some(content) = window.contentView() {
            let b = content.bounds();
            webview.set_frame(0.0, 0.0, b.size.width, b.size.height);
            webview.webview.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content.addSubview(&webview.webview);
        }
        webview.load_file_url(file);
        window.makeKeyAndOrderFront(None);

        let mut st = self.state.borrow_mut();
        st.view_roles.insert(
            view_id,
            ViewRole::Document { doc_url },
        );
        if let Some(ws) = st.workspaces.get_mut(window_id) {
            ws.docs.insert(
                view_id,
                ChildWindow {
                    window,
                    webview,
                    _win_delegate: win_delegate,
                },
            );
        }
    }

    fn show_downloads_window(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str) {
        let existing_win = {
            let st = self.state.borrow();
            st.workspaces
                .get(window_id)
                .and_then(|ws| ws.downloads_panel.as_ref().map(|p| p.window.clone()))
        };
        if let Some(win) = existing_win {
            win.makeKeyAndOrderFront(None);
            self.notify_workspace(mtm, window_id);
            return;
        }
        let Some(store) = self
            .state
            .borrow()
            .workspaces
            .get(window_id)
            .map(|w| w.data_store.clone())
        else {
            return;
        };
        let view_id = self.alloc_view_id();
        let callbacks = Rc::new(WorkspaceCallbacks {
            controller: Rc::clone(self),
        });
        let webview = EngineWebView::new(
            mtm,
            view_id,
            SessionKind::PersistentDefault,
            &store,
            callbacks,
            EngineViewOptions {
                register_ui_scheme: true,
                register_chrome_bridge: true,
                install_meta_hooks: false,
            },
        );
        let rect = CGRect::new(CGPoint::new(240.0, 200.0), CGSize::new(460.0, 540.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Resizable;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("Downloads"));
        window.setMinSize(NSSize::new(380.0, 320.0));
        unsafe { window.setReleasedWhenClosed(false) };

        let ctrl_close = Rc::clone(self);
        let wid_close = window_id.to_string();
        let win_delegate = WorkspaceWindowDelegate::new(
            mtm,
            Rc::new(|| {}),
            Rc::new(|| {}),
            Rc::new(|| true),
            Rc::new(move || {
                let panel_opt = {
                    let mut st = ctrl_close.state.borrow_mut();
                    st.view_roles.remove(&view_id);
                    st.workspaces
                        .get_mut(&wid_close)
                        .and_then(|ws| ws.downloads_panel.take())
                };
                if let Some(panel) = panel_opt {
                    panel.webview.close_and_detach();
                }
            }),
        );
        window.setDelegate(Some(ProtocolObject::from_ref(&*win_delegate)));

        if let Some(content) = window.contentView() {
            let b = content.bounds();
            webview.set_frame(0.0, 0.0, b.size.width, b.size.height);
            webview.webview.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content.addSubview(&webview.webview);
        }
        webview.load_url(DOWNLOADS_UI_URL);
        window.makeKeyAndOrderFront(None);

        {
            let mut st = self.state.borrow_mut();
            st.view_roles.insert(
                view_id,
                ViewRole::Downloads {
                    window_id: window_id.to_string(),
                },
            );
            if let Some(ws) = st.workspaces.get_mut(window_id) {
                ws.downloads_panel = Some(DownloadsWindow {
                    window,
                    webview,
                    _win_delegate: win_delegate,
                });
            }
        }
        self.notify_workspace(mtm, window_id);
    }

    fn execute_download_command(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        action: &str,
        id: Option<&str>,
    ) -> Value {
        if action == "state" {
            self.notify_workspace(mtm, window_id);
            return json!({ "ok": true });
        }
        let privacy_busy = self
            .state
            .borrow()
            .workspaces
            .get(window_id)
            .is_some_and(|w| w.model.privacy_busy);
        if privacy_busy {
            return json!({ "error": "Browsing data is being cleared." });
        }
        if action == "clear" {
            self.state.borrow_mut().shared_downloads.clear_history();
            self.notify_all(mtm);
            return json!({ "ok": true });
        }
        if action == "folder" {
            let dir = self.downloads_dir_for();
            if let Err(err) = open_path_with_default_app(&dir) {
                return json!({ "error": err });
            }
            return json!({ "ok": true });
        }
        let Some(rec_id) = id else {
            return json!({ "error": "Invalid download." });
        };

        if matches!(action, "pause" | "resume" | "cancel") {
            if action == "cancel" || action == "pause" {
                let is_pause = action == "pause";
                let dl_opt = {
                    let mut st = self.state.borrow_mut();
                    let Some(dl_id) = st.download_by_record.get(rec_id).copied() else {
                        if !is_pause && st.paused_downloads.remove(rec_id).is_some() {
                            st.shared_downloads.finish_download(
                                rec_id,
                                DownloadState::Cancelled,
                                None,
                            );
                            drop(st);
                            self.notify_all(mtm);
                            return json!({ "ok": true });
                        }
                        return json!({ "error": "Download is no longer active." });
                    };
                    if let Some(active) = st.active_downloads.get_mut(&dl_id) {
                        active.stop_intent = Some(if is_pause {
                            DownloadStopIntent::Pause
                        } else {
                            DownloadStopIntent::Cancel
                        });
                        Some((dl_id, active.download.clone()))
                    } else {
                        None
                    }
                };
                if let Some((dl_id, dl)) = dl_opt {
                    let ctrl = Rc::clone(self);
                    let rec_owned = rec_id.to_string();
                    cancel_download(&dl, move |resume_bytes| {
                        let mut st = ctrl.state.borrow_mut();
                        let paused_info = st.active_downloads.get_mut(&dl_id).map(|active| {
                            active.resume_data = resume_bytes.clone();
                            (
                                active.window_id.clone(),
                                active.owner_view_id,
                                active.dest_path.clone(),
                            )
                        });
                        if is_pause {
                            if let (Some(bytes_vec), Some((wid, owner_vid, dest_path))) =
                                (resume_bytes.clone(), paused_info)
                            {
                                st.paused_downloads.insert(
                                    rec_owned.clone(),
                                    PausedDownload {
                                        owner_view_id: owner_vid,
                                        window_id: wid,
                                        dest_path,
                                        resume_data: bytes_vec,
                                    },
                                );
                            }
                            let bytes = st
                                .shared_downloads
                                .find(&rec_owned)
                                .map(|e| e.record.bytes)
                                .unwrap_or(0);
                            let total = st
                                .shared_downloads
                                .find(&rec_owned)
                                .map(|e| e.record.total)
                                .unwrap_or(0);
                            st.shared_downloads.update_progress(
                                &rec_owned,
                                bytes,
                                total,
                                DownloadState::Paused,
                                resume_bytes.is_some(),
                            );
                        } else {
                            st.paused_downloads.remove(&rec_owned);
                            st.shared_downloads.finish_download(
                                &rec_owned,
                                DownloadState::Cancelled,
                                None,
                            );
                        }
                        drop(st);
                        if let Some(mtm_now) = MainThreadMarker::new() {
                            ctrl.notify_all(mtm_now);
                        }
                    });
                }
                return json!({ "ok": true });
            }
            if action == "resume" {
                let paused_opt = {
                    let mut st = self.state.borrow_mut();
                    if let Some(p) = st.paused_downloads.remove(rec_id) {
                        Some(p)
                    } else if let Some(dl_id) = st.download_by_record.get(rec_id).copied() {
                        st.active_downloads.get(&dl_id).and_then(|a| {
                            a.resume_data.clone().map(|data| PausedDownload {
                                owner_view_id: a.owner_view_id,
                                window_id: a.window_id.clone(),
                                dest_path: a.dest_path.clone(),
                                resume_data: data,
                            })
                        })
                    } else {
                        None
                    }
                };
                let Some(paused) = paused_opt else {
                    return json!({ "error": "This download cannot be resumed." });
                };
                let wid = paused.window_id.clone();
                let owner_vid = paused.owner_view_id;
                let dest_path = paused.dest_path.clone();
                let rec_owned = rec_id.to_string();
                let ctrl = Rc::clone(self);
                let mut resumed = false;
                {
                    let st = self.state.borrow();
                    if let Some(ws) = st.workspaces.get(&wid) {
                        let target_ev = if let Some(ViewRole::Tab { tab_id, .. }) =
                            st.view_roles.get(&owner_vid)
                        {
                            ws.tab_views.get(tab_id)
                        } else {
                            None
                        };
                        let ev = target_ev.unwrap_or(&ws.chrome_view);
                        let rec_for_cb = rec_owned.clone();
                        let wid_for_cb = wid.clone();
                        let dest_for_cb = dest_path.clone();
                        ev.resume_download(&paused.resume_data, move |new_dl_id, new_dl| {
                            let mut st_cb = ctrl.state.borrow_mut();
                            st_cb.download_by_record.insert(rec_for_cb.clone(), new_dl_id);
                            st_cb.active_downloads.insert(
                                new_dl_id,
                                ActiveDownload {
                                    download: new_dl,
                                    owner_view_id: owner_vid,
                                    window_id: wid_for_cb.clone(),
                                    record_id: rec_for_cb.clone(),
                                    dest_path: dest_for_cb.clone(),
                                    resume_data: None,
                                    stop_intent: None,
                                },
                            );
                            let cur_bytes = st_cb
                                .shared_downloads
                                .find(&rec_for_cb)
                                .map(|e| e.record.bytes)
                                .unwrap_or(0);
                            let cur_total = st_cb
                                .shared_downloads
                                .find(&rec_for_cb)
                                .map(|e| e.record.total)
                                .unwrap_or(0);
                            st_cb.shared_downloads.update_progress(
                                &rec_for_cb,
                                cur_bytes,
                                cur_total,
                                DownloadState::Downloading,
                                false,
                            );
                            drop(st_cb);
                            if let Some(mtm_now) = MainThreadMarker::new() {
                                ctrl.notify_all(mtm_now);
                            }
                        });
                        resumed = true;
                    }
                }
                if !resumed {
                    self.state.borrow_mut().paused_downloads.insert(rec_owned, paused);
                    return json!({ "error": "Source window is no longer available." });
                }
                return json!({ "ok": true });
            }
        }

        if !matches!(action, "open" | "reveal") {
            return json!({ "error": "Unknown download action." });
        }

        let target_path = {
            let mut st = self.state.borrow_mut();
            let path_str = st
                .shared_downloads
                .find(rec_id)
                .filter(|e| e.record.state == DownloadState::Completed)
                .and_then(|e| e.record.path.clone());
            let Some(path_str) = path_str else {
                return json!({ "error": "This download is not ready to open." });
            };
            let path = PathBuf::from(&path_str);
            if !path.is_file() {
                st.shared_downloads.mark_missing(rec_id, true);
                drop(st);
                self.notify_all(mtm);
                return json!({ "error": "File was moved or deleted. Download it again or locate it in Finder." });
            }
            st.shared_downloads.mark_missing(rec_id, false);
            path
        };

        if action == "reveal" {
            if let Some(ops) = &mut self.state.borrow_mut().test_shell_ops {
                ops.push(("reveal".to_string(), target_path));
                return json!({ "ok": true });
            }
            reveal_in_finder(&target_path);
            return json!({ "ok": true });
        }

        if target_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            return match self.open_local_pdf(mtm, window_id, &target_path.to_string_lossy()) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => json!({ "error": e }),
            };
        }

        let mode = fs::symlink_metadata(&target_path)
            .ok()
            .map(|m| m.permissions().mode());
        if is_risky_download(&target_path, mode) {
            let name = target_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "this file".to_string());
            let ok = confirm_dialog(
                mtm,
                &format!("Open {name}?"),
                "This file can run software on your Mac. Open it only if you trust its source.",
                "Open",
                "Cancel",
                false,
            );
            if !ok {
                return json!({ "ok": true });
            }
        }
        if let Some(ops) = &mut self.state.borrow_mut().test_shell_ops {
            ops.push(("open".to_string(), target_path));
            return json!({ "ok": true });
        }
        match open_path_with_default_app(&target_path) {
            Ok(()) => json!({ "ok": true }),
            Err(e) => json!({ "error": e }),
        }
    }

    pub fn handle_menu_action(self: &Rc<Self>, mtm: MainThreadMarker, action: &str) {
        let Some(wid) = self.focused_window_id(mtm) else {
            return;
        };
        let _ = self.execute_browser_command(mtm, &wid, action, Value::Null);
    }

    pub fn execute_browser_command(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        action: &str,
        value: Value,
    ) -> Result<Value, String> {
        if action == "dragWindow" {
            let app = NSApplication::sharedApplication(mtm);
            if let Some(event) = app.currentEvent() {
                let win_opt = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .map(|ws| ws.window.clone());
                if let Some(win) = win_opt {
                    win.performWindowDragWithEvent(&event);
                }
            }
            return Ok(json!(true));
        }

        if action == "state" {
            self.notify_workspace(mtm, window_id);
            return Ok(json!(true));
        }

        let privacy_busy = self
            .state
            .borrow()
            .workspaces
            .get(window_id)
            .is_some_and(|w| w.model.privacy_busy);
        if privacy_busy && action != "stopAgent" {
            return Ok(json!(false));
        }

        match action {
            "navigate" => {
                let raw = value.as_str().unwrap_or("");
                if raw.starts_with("file:") {
                    self.open_local_pdf(mtm, window_id, raw)?;
                    return Ok(json!(true));
                }
                let (search_engine, active_tab_id) = {
                    let st = self.state.borrow();
                    let se = st.settings.value.search_engine.into();
                    let tid = st.workspaces.get(window_id).and_then(|w| w.model.active);
                    (se, tid)
                };
                let Some(tid) = active_tab_id else {
                    return Ok(json!(false));
                };
                let target_url = address_url(raw, search_engine).map_err(|e| e.to_string())?;
                {
                    let mut st = self.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(window_id)
                        && let Some(tab) = ws.model.tab_mut(tid)
                    {
                        tab.url = target_url.clone();
                        tab.error.clear();
                    }
                }
                self.ensure_tab_attached(mtm, window_id, tid);
                let nav_wv = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .and_then(|ws| ws.tab_views.get(&tid).map(|v| v.webview.clone()));
                if let Some(wv) = nav_wv {
                    if target_url == HOME_URL {
                        load_url_on(&wv, HOME_UI_URL);
                    } else {
                        load_url_on(&wv, &target_url);
                    }
                }
            }
            "new" => {
                let url = value.as_str().unwrap_or(HOME_URL);
                let tid = self.new_tab_in_workspace(mtm, window_id, url, false);
                if url == HOME_URL && tid.is_some() {
                    let chrome_wv = self
                        .state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .map(|ws| ws.chrome_view.webview.clone());
                    if let Some(wv) = chrome_wv {
                        eval_page_js_on(&wv, "window.__gensengEmit?.('focus')", |_| {});
                    }
                }
            }
            "close" => {
                let tid = value.as_u64().or_else(|| {
                    self.state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .and_then(|w| w.model.active)
                });
                if let Some(id) = tid {
                    self.close_tab(mtm, window_id, id, false);
                }
            }
            "forceClose" => {
                let tid = value.as_u64().or_else(|| {
                    self.state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .and_then(|w| w.model.active)
                });
                if let Some(id) = tid
                    && confirm_dialog(
                        mtm,
                        "Force close this tab?",
                        "Unsaved changes in this tab will be lost.",
                        "Force Close",
                        "Cancel",
                        true,
                    )
                {
                    self.close_tab(mtm, window_id, id, true);
                }
            }
            "select" => {
                if let Some(id) = value.as_u64() {
                    self.select_tab(mtm, window_id, id);
                }
            }
            "reopen" => {
                let reopened = {
                    let mut st = self.state.borrow_mut();
                    st.workspaces
                        .get_mut(window_id)
                        .and_then(|w| w.model.reopen_closed())
                };
                if let Some(id) = reopened {
                    self.ensure_tab_attached(mtm, window_id, id);
                    let mut st = self.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(window_id) {
                        ws.save_browser_state();
                    }
                }
            }
            "duplicate" => {
                let url = {
                    let st = self.state.borrow();
                    let ws = st.workspaces.get(window_id);
                    ws.and_then(|w| {
                        let tid = value.as_u64().or(w.model.active)?;
                        w.model.tab(tid).map(|t| t.url.clone())
                    })
                };
                if let Some(u) = url {
                    self.new_tab_in_workspace(mtm, window_id, &u, false);
                }
            }
            "mute" => {
                let st = self.state.borrow_mut();
                let mut st = st;
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    let tid = value.as_u64().or(ws.model.active);
                    if let Some(id) = tid
                        && let Some(tab) = ws.model.tab_mut(id)
                    {
                        tab.muted = !tab.muted;
                        let muted = tab.muted;
                        if let Some(view) = ws.tab_views.get(&id) {
                            view.set_muted(muted);
                        }
                    }
                }
            }
            "reorderTab" => {
                let id = value.get("id").and_then(|v| v.as_u64());
                let before_id = value.get("beforeId").and_then(|v| v.as_u64());
                if let Some(tid) = id {
                    let mut st = self.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(window_id)
                        && ws.model.reorder_tab(tid, before_id)
                    {
                        ws.save_browser_state();
                    }
                }
            }
            "moveLeft" | "moveRight" => {
                let delta = if action == "moveLeft" { -1 } else { 1 };
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id)
                    && let Some(tid) = value.as_u64().or(ws.model.active)
                    && ws.model.move_tab(tid, delta)
                {
                    ws.save_browser_state();
                }
            }
            "nextTab" | "previousTab" => {
                let next_id = {
                    let mut st = self.state.borrow_mut();
                    st.workspaces
                        .get_mut(window_id)
                        .and_then(|w| w.model.cycle_tab(action == "nextTab"))
                };
                if let Some(tid) = next_id {
                    self.ensure_tab_attached(mtm, window_id, tid);
                    self.enforce_economy_budget(mtm, window_id);
                }
            }
            "back" | "forward" | "reload" | "retry" | "zoomIn" | "zoomOut" | "zoomReset" | "print" => {
                let targets = {
                    let st = self.state.borrow();
                    st.workspaces.get(window_id).and_then(|ws| {
                        let tid = ws.model.active?;
                        let view = ws.tab_views.get(&tid)?;
                        Some((view.webview.clone(), ws.window.clone()))
                    })
                };
                if let Some((wv, win)) = targets {
                    match action {
                        "back" => unsafe {
                            let _ = wv.goBack();
                        },
                        "forward" => unsafe {
                            let _ = wv.goForward();
                        },
                        "reload" => unsafe {
                            if wv.isLoading() {
                                wv.stopLoading();
                            } else {
                                let _ = wv.reload();
                            }
                        },
                        "retry" => unsafe {
                            let _ = wv.reloadFromOrigin();
                        },
                        "zoomIn" => unsafe {
                            let z = wv.pageZoom();
                            wv.setPageZoom((z + 0.1).clamp(0.5, 3.0));
                        },
                        "zoomOut" => unsafe {
                            let z = wv.pageZoom();
                            wv.setPageZoom((z - 0.1).clamp(0.5, 3.0));
                        },
                        "zoomReset" => unsafe {
                            wv.setPageZoom(1.0);
                        },
                        "print" => print_webview(&wv, mtm, Some(&win)),
                        _ => {}
                    }
                }
            }
            "home" => {
                return self.execute_browser_command(
                    mtm,
                    window_id,
                    "navigate",
                    Value::String(HOME_URL.to_string()),
                );
            }
            "focus" => {
                let target = {
                    let st = self.state.borrow();
                    st.workspaces
                        .get(window_id)
                        .map(|ws| (ws.window.clone(), ws.chrome_view.webview.clone()))
                };
                if let Some((win, wv)) = target {
                    win.makeFirstResponder(Some(&wv));
                    eval_page_js_on(&wv, "window.__gensengEmit?.('focus')", |_| {});
                }
            }
            "find" => {
                let target = {
                    let st = self.state.borrow();
                    st.workspaces
                        .get(window_id)
                        .map(|ws| (ws.window.clone(), ws.chrome_view.webview.clone()))
                };
                if let Some((win, wv)) = target {
                    win.makeFirstResponder(Some(&wv));
                    eval_page_js_on(&wv, "window.__gensengEmit?.('find')", |_| {});
                }
            }
            "findText" => {
                let q = value.as_str().unwrap_or("");
                if q.len() < 1000 {
                    let wv_opt = {
                        let st = self.state.borrow();
                        st.workspaces.get(window_id).and_then(|ws| {
                            let tid = ws.model.active?;
                            ws.tab_views.get(&tid).map(|v| v.webview.clone())
                        })
                    };
                    if let Some(wv) = wv_opt {
                        find_in_webview(&wv, mtm, q, |_| {});
                    }
                }
            }
            "bookmark" => {
                let updated = {
                    let mut st = self.state.borrow_mut();
                    let is_private = st
                        .workspaces
                        .get(window_id)
                        .is_some_and(|w| w.model.private_mode);
                    let ok = st
                        .workspaces
                        .get_mut(window_id)
                        .is_some_and(|w| w.model.bookmark_current());
                    if ok && !is_private {
                        let bms = st
                            .workspaces
                            .get(window_id)
                            .map(|w| w.model.bookmarks.clone())
                            .unwrap_or_default();
                        st.shared_bookmarks = bms.clone();
                        for w in st.workspaces.values_mut() {
                            if !w.model.private_mode {
                                w.model.bookmarks = bms.clone();
                                w.save_browser_state();
                            }
                        }
                    }
                    ok
                };
                if updated {
                    self.notify_all(mtm);
                }
            }
            "deleteBookmark" => {
                if let Some(url) = value.as_str() {
                    let mut st = self.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(window_id)
                        && ws.model.delete_bookmark(url)
                    {
                        if !ws.model.private_mode {
                            let bms = ws.model.bookmarks.clone();
                            st.shared_bookmarks = bms.clone();
                            for w in st.workspaces.values_mut() {
                                if !w.model.private_mode {
                                    w.model.bookmarks = bms.clone();
                                    w.save_browser_state();
                                }
                            }
                        }
                    }
                    drop(st);
                    self.notify_all(mtm);
                }
            }
            "pin" | "pinTab" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    let tid = value.as_u64().or(ws.model.active);
                    if let Some(id) = tid
                        && let Some(tab) = ws.model.tab_mut(id)
                    {
                        tab.pinned = !tab.pinned;
                        ws.save_browser_state();
                    }
                }
            }
            "economy" => {
                let currently_on = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .is_some_and(|w| w.model.economy);
                let mut allow = true;
                if !currently_on {
                    allow = confirm_dialog(
                        mtm,
                        "Enable Economy mode?",
                        "Targets four live tabs by unloading eligible background pages when you switch tabs. Pages reload and lose history/state. Colab, sign-in, pinned tabs, typed-in pages and active media/downloads are excluded.",
                        "Enable",
                        "Cancel",
                        true,
                    );
                }
                if allow {
                    {
                        let mut st = self.state.borrow_mut();
                        if let Some(ws) = st.workspaces.get_mut(window_id) {
                            ws.model.economy = !ws.model.economy;
                            ws.save_browser_state();
                        }
                    }
                    self.enforce_economy_budget(mtm, window_id);
                }
            }
            "sleep" => {
                if confirm_dialog(
                    mtm,
                    "Unload eligible inactive tabs?",
                    "Pages reload when selected; history and unsaved state can be lost. Colab, Google sign-in, pinned, typed-in, media-permitted, loading, audible and downloading tabs are excluded.",
                    "Unload",
                    "Cancel",
                    true,
                ) {
                    let ids: Vec<u64> = self
                        .state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .map(|w| w.model.tabs.iter().map(|t| t.id).collect())
                        .unwrap_or_default();
                    for tid in ids {
                        self.unload_tab(mtm, window_id, tid);
                    }
                    if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                        ws.model.message =
                            "Eligible inactive tabs unloaded; protected work stays live."
                                .to_string();
                        ws.save_browser_state();
                    }
                }
            }
            "sidebar" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    ws.model.sidebar_open = !ws.model.sidebar_open;
                    ws.layout();
                    ws.save_browser_state();
                }
            }
            "history" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    ws.model.history_open = !ws.model.history_open;
                    ws.model.settings_open = false;
                    ws.layout();
                }
            }
            "settings" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    ws.model.settings_open = !ws.model.settings_open;
                    ws.model.history_open = false;
                    ws.layout();
                }
            }
            "updateSettings" => {
                if let Ok(patch) = serde_json::from_value::<BrowserSettingsPatch>(value) {
                    let appearance = {
                        let mut st = self.state.borrow_mut();
                        let _ = st.settings.update(patch);
                        st.settings.value.appearance
                    };
                    apply_appearance(mtm, appearance);
                    self.notify_all(mtm);
                }
            }
            "clearHistory" => {
                if confirm_dialog(mtm, "Clear browsing history?", "", "Clear", "Cancel", false) {
                    self.state.borrow_mut().shared_history.clear();
                    self.notify_all(mtm);
                }
            }
            "deleteHistory" => {
                if let Some(url) = value.as_str() {
                    self.state.borrow_mut().shared_history.remove(url);
                    self.notify_all(mtm);
                }
            }
            "createGroup" => {
                if let Some(name) = value.as_str() {
                    let created_active = {
                        let mut st = self.state.borrow_mut();
                        if let Some(ws) = st.workspaces.get_mut(window_id)
                            && ws.model.create_group(name).is_some()
                        {
                            ws.layout();
                            ws.save_browser_state();
                            ws.model.active
                        } else {
                            None
                        }
                    };
                    if let Some(tid) = created_active {
                        self.ensure_tab_attached(mtm, window_id, tid);
                    }
                }
            }
            "renameGroup" => {
                let id = value.get("id").and_then(|v| v.as_str());
                let name = value.get("name").and_then(|v| v.as_str());
                if let (Some(gid), Some(gname)) = (id, name) {
                    let mut st = self.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(window_id)
                        && ws.model.rename_group(gid, gname)
                    {
                        ws.save_browser_state();
                    }
                }
            }
            "deleteGroup" => {
                if let Some(gid) = value.as_str() {
                    let gname = self
                        .state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .and_then(|w| w.model.groups.iter().find(|g| g.id == gid))
                        .map(|g| g.name.clone());
                    if let Some(name) = gname
                        && gid != "default"
                        && confirm_dialog(
                            mtm,
                            &format!("Delete “{name}”?"),
                            "Its tabs will move to Tabs and stay open.",
                            "Delete Group",
                            "Cancel",
                            false,
                        )
                    {
                        let mut st = self.state.borrow_mut();
                        if let Some(ws) = st.workspaces.get_mut(window_id) {
                            ws.model.delete_group(gid);
                            ws.save_browser_state();
                        }
                    }
                }
            }
            "selectGroup" => {
                if let Some(gid) = value.as_str() {
                    let next_tid = {
                        let mut st = self.state.borrow_mut();
                        if let Some(ws) = st.workspaces.get_mut(window_id)
                            && ws.model.select_group(gid)
                        {
                            ws.save_browser_state();
                            ws.model.active
                        } else {
                            None
                        }
                    };
                    if let Some(tid) = next_tid {
                        self.ensure_tab_attached(mtm, window_id, tid);
                    }
                }
            }
            "moveToGroup" => {
                let tid = value.get("id").and_then(|v| v.as_u64());
                let gid = value.get("groupId").and_then(|v| v.as_str());
                if let (Some(tab_id), Some(group_id)) = (tid, gid) {
                    let next_tid = {
                        let mut st = self.state.borrow_mut();
                        if let Some(ws) = st.workspaces.get_mut(window_id)
                            && ws.model.move_to_group(tab_id, group_id)
                        {
                            ws.save_browser_state();
                            ws.model.active
                        } else {
                            None
                        }
                    };
                    if let Some(id) = next_tid {
                        self.ensure_tab_attached(mtm, window_id, id);
                    }
                }
            }
            "newWindow" => {
                self.create_workspace(mtm, Uuid::new_v4().to_string(), false, true);
            }
            "newPrivateWindow" => {
                self.create_workspace(mtm, Uuid::new_v4().to_string(), true, true);
            }
            "openPDF" => {
                if let Some(path) = choose_pdf_dialog(mtm) {
                    self.open_local_pdf(mtm, window_id, &path.to_string_lossy())?;
                }
            }
            "savePDF" => {
                let Some(dest) = save_file_dialog(mtm, "Genseng-page.pdf") else {
                    return Ok(json!(true));
                };
                let (tx, rx) = mpsc::channel();
                {
                    let st = self.state.borrow();
                    if let Some(ws) = st.workspaces.get(window_id)
                        && let Some(tid) = ws.model.active
                        && let Some(view) = ws.tab_views.get(&tid)
                    {
                        view.export_pdf(mtm, move |res| {
                            let _ = tx.send(res);
                        });
                    } else {
                        return Err("No active page".to_string());
                    }
                }
                let pdf_bytes = pump_until(&rx, Duration::from_secs(15))??;
                fs::write(&dest, pdf_bytes).map_err(|e| e.to_string())?;
                if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                    ws.model.message = "PDF saved.".to_string();
                }
            }
            "downloadList" => {
                self.show_downloads_window(mtm, window_id);
            }
            "external" => {
                let url = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .and_then(|w| w.model.current_tab().map(|t| t.url.clone()))
                    .unwrap_or_default();
                if is_web_url(&url) {
                    open_external_url(&url);
                }
            }
            "makeDefault" => {
                let (_, msg) = request_default_browser();
                info_dialog(mtm, "Default Browser", &msg);
            }
            "defaultStatus" => {
                let msg = if is_default_browser() {
                    "Genseng is your default browser."
                } else {
                    "Genseng is not the default for both HTTP and HTTPS."
                };
                info_dialog(mtm, "Default Browser Status", msg);
            }
            "checkUpdates" => {
                if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                    ws.model.message =
                        "Updates are unavailable in this build. Release hosting must be configured."
                            .to_string();
                }
            }
            "agent" => {
                let agent_opt = self.agent.borrow().clone();
                if let Some(agent) = agent_opt {
                    agent.show_panel(mtm);
                }
            }
            "stopAgent" => {
                let agent_opt = self.agent.borrow().clone();
                if let Some(agent) = agent_opt {
                    agent.stop(mtm);
                }
            }
            "capture" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    if let Some(tid) = ws.model.active {
                        ws.capture.start(tid, now_epoch_ms());
                        ws.model.message =
                            "Recording this tab for 2 minutes. Reproduce the issue, then Export Diagnostics."
                                .to_string();
                    } else {
                        ws.model.message = "Select a live website tab first.".to_string();
                    }
                }
            }
            "stopCapture" => {
                let mut st = self.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(window_id) {
                    ws.capture.stop(now_epoch_ms());
                    ws.model.message = "Capture stopped. Export Diagnostics to save it.".to_string();
                }
            }
            "diagnostics" => {
                if let Some(dest) = save_file_dialog(mtm, "Genseng-diagnostics.json") {
                    let report = {
                        let mut st = self.state.borrow_mut();
                        let events = st.stability.events.clone();
                        let ws = st.workspaces.get_mut(window_id);
                        ws.map(|w| {
                            w.capture.stop(now_epoch_ms());
                            let tab = w.model.current_tab();
                            json!({
                                "version": env!("CARGO_PKG_VERSION"),
                                "platform": "darwin",
                                "os": os_version_string(),
                                "engine": "WKWebView",
                                "origin": tab.and_then(|t| https_origin(&t.url)).unwrap_or_else(|| "home".to_string()),
                                "consoleErrorCount": tab.map(|t| t.console_errors).unwrap_or(0),
                                "economy": w.model.economy,
                                "liveTabs": w.model.tabs.iter().filter(|t| t.live).count(),
                                "events": events,
                                "compatibility": w.capture.snapshot(now_epoch_ms()),
                            })
                        })
                    };
                    if let Some(rep) = report {
                        let _ = write_json_private(&dest, &rep);
                        if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                            ws.model.message =
                                "Diagnostics saved (no cookies, page content or URL query)."
                                    .to_string();
                        }
                    }
                }
            }
            "performance" => {
                if !self.metrics_busy.get() {
                    self.metrics_busy.set(true);
                    let mem = resident_memory_mib();
                    let (live, total) = self
                        .state
                        .borrow()
                        .workspaces
                        .get(window_id)
                        .map(|w| {
                            (
                                w.model.tabs.iter().filter(|t| t.live).count(),
                                w.model.tabs.len(),
                            )
                        })
                        .unwrap_or((0, 0));
                    info_dialog(
                        mtm,
                        "Genseng performance snapshot",
                        &format!(
                            "Live tabs: {live} of {total}\nHost process memory: {mem:.1} MiB\nEngine: macOS WKWebView (out-of-process WebContent per tab)"
                        ),
                    );
                    self.metrics_busy.set(false);
                }
            }
            "recover" => {
                let active_id = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .and_then(|w| w.model.active);
                if let Some(tid) = active_id
                    && confirm_dialog(
                        mtm,
                        "Recover this page?",
                        "The page will restart. Unsaved changes can be lost.",
                        "Reload Page",
                        "Cancel",
                        true,
                    )
                {
                    let (old_view, old_vid, tab_url) = {
                        let mut st = self.state.borrow_mut();
                        let Some(ws) = st.workspaces.get_mut(window_id) else {
                            return Ok(json!(false));
                        };
                        let url = ws
                            .model
                            .tab(tid)
                            .map(|t| t.url.clone())
                            .unwrap_or_else(|| HOME_URL.to_string());
                        if let Some(tab) = ws.model.tab_mut(tid) {
                            tab.live = false;
                            tab.error.clear();
                        }
                        let view = ws.tab_views.remove(&tid);
                        let vid = view.as_ref().map(|v| v.view_id);
                        (view, vid, url)
                    };
                    if let Some(vid) = old_vid {
                        self.state.borrow_mut().view_roles.remove(&vid);
                    }
                    if let Some(view) = old_view {
                        view.close_and_detach();
                    }
                    self.state.borrow_mut().stability.push(StabilityEvent {
                        time: now_epoch_ms().to_string(),
                        kind: "manual-recovery".to_string(),
                        tab_id: Some(tid),
                        origin: https_origin(&tab_url).unwrap_or_else(|| "home".to_string()),
                        reason: None,
                        code: None,
                        exit_code: None,
                    });
                    self.ensure_tab_attached(mtm, window_id, tid);
                }
            }
            "revokePermissions" => {
                let active_id = self
                    .state
                    .borrow()
                    .workspaces
                    .get(window_id)
                    .and_then(|w| w.model.active);
                if let Some(tid) = active_id
                    && confirm_dialog(
                        mtm,
                        "Revoke this tab’s website permissions?",
                        "The page will reload to stop camera and microphone use. Save edits first.",
                        "Revoke and Reload",
                        "Cancel",
                        false,
                    )
                {
                    let (old_view, old_vid) = {
                        let mut st = self.state.borrow_mut();
                        let Some(ws) = st.workspaces.get_mut(window_id) else {
                            return Ok(json!(false));
                        };
                        ws.permission_grants.clear_tab(tid);
                        if let Some(tab) = ws.model.tab_mut(tid) {
                            tab.media_granted = false;
                            tab.live = false;
                        }
                        let view = ws.tab_views.remove(&tid);
                        let vid = view.as_ref().map(|v| v.view_id);
                        (view, vid)
                    };
                    if let Some(vid) = old_vid {
                        self.state.borrow_mut().view_roles.remove(&vid);
                    }
                    if let Some(view) = old_view {
                        view.revoke_media_capture();
                        view.close_and_detach();
                    }
                    self.ensure_tab_attached(mtm, window_id, tid);
                    if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                        ws.model.message = "Tab permissions revoked.".to_string();
                    }
                }
            }
            "clearData" | "clearSiteData" => {
                let site_only = action == "clearSiteData";
                let site = {
                    let st = self.state.borrow();
                    st.workspaces
                        .get(window_id)
                        .and_then(|w| w.model.current_tab())
                        .and_then(|t| https_origin(&t.url))
                };
                if site_only && site.is_none() {
                    if let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                        ws.model.message = "Select an HTTPS website first.".to_string();
                    }
                    self.notify_workspace(mtm, window_id);
                    return Ok(json!(false));
                }
                let site_target = site.filter(|_| site_only);
                let msg = if let Some(ref s) = site_target {
                    format!("Clear data for {s}?")
                } else {
                    "Clear all browsing data?".to_string()
                };
                let detail = "All personal tabs and popups will close to stop websites recreating data. Bookmarks and downloaded files are kept. The temporary Agent Workspace will stop.";
                if confirm_dialog(mtm, &msg, detail, "Clear Data", "Cancel", true) {
                    self.clear_browsing_data(mtm, window_id, site_target);
                }
            }
            "sitePermissions" => {
                self.show_site_permissions_menu(mtm, window_id);
            }
            "menu" => {
                self.show_browser_menu(mtm, window_id);
            }
            "allTabs" => {
                self.show_all_tabs_menu(mtm, window_id);
            }
            "tabMenu" => {
                if let Some(tid) = value.as_u64() {
                    self.show_tab_context_menu(mtm, window_id, tid);
                }
            }
            _ => return Err("Unknown browser command".to_string()),
        }

        self.notify_workspace(mtm, window_id);
        Ok(json!(true))
    }

    fn clear_browsing_data(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        site_origin: Option<String>,
    ) {
        let agent_opt = self.agent.borrow().clone();
        if let Some(agent) = agent_opt {
            agent.stop(mtm);
        }
        let site_only = site_origin.is_some();
        let (target_store, popups_to_close, detached_views) = {
            let mut st = self.state.borrow_mut();
            let is_private = st
                .workspaces
                .get(window_id)
                .is_some_and(|w| w.model.private_mode);
            let mut detached_views = Vec::new();
            let mut popups_to_close = Vec::new();
            let mut removed_vids = Vec::new();
            let wids: Vec<String> = if is_private {
                vec![window_id.to_string()]
            } else {
                st.workspaces
                    .iter()
                    .filter(|(_, w)| !w.model.private_mode)
                    .map(|(k, _)| k.clone())
                    .collect()
            };

            for wid in &wids {
                if let Some(ws) = st.workspaces.get_mut(wid) {
                    ws.model.privacy_busy = true;
                    ws.capture.reset();
                    ws.model.tabs.clear();
                    ws.model.active = None;
                    ws.model.recently_closed.clear();
                    for (_, v) in ws.tab_views.drain() {
                        removed_vids.push(v.view_id);
                        detached_views.push(v);
                    }
                    for (_, p) in ws.popups.drain() {
                        removed_vids.push(p.webview.view_id);
                        popups_to_close.push(p.window);
                        detached_views.push(p.webview);
                    }
                    if !site_only {
                        ws.pdf_allowlist.clear();
                    }
                    ws.save_browser_state();
                }
            }
            for vid in removed_vids {
                st.view_roles.remove(&vid);
            }
            if !site_only {
                st.shared_downloads.clear_history();
                st.shared_history.clear();
                st.stability.clear();
            }
            let store = st
                .workspaces
                .get(window_id)
                .map(|w| w.data_store.clone())
                .unwrap_or_else(|| st.default_store.clone());
            (store, popups_to_close, detached_views)
        };
        for w in popups_to_close {
            w.close();
        }
        for v in detached_views {
            v.close_and_detach();
        }

        let hosts = site_origin
            .and_then(|o| url::Url::parse(&o).ok())
            .and_then(|u| u.host_str().map(|h| vec![h.to_string()]));
        let ctrl = Rc::clone(self);
        let wid_owned = window_id.to_string();
        clear_website_data(mtm, &target_store, hosts, move || {
            let Some(mtm_now) = MainThreadMarker::new() else {
                return;
            };
            let wids: Vec<String> = {
                let mut st = ctrl.state.borrow_mut();
                let is_private = st
                    .workspaces
                    .get(&wid_owned)
                    .is_some_and(|w| w.model.private_mode);
                let list: Vec<String> = if is_private {
                    vec![wid_owned.clone()]
                } else {
                    st.workspaces
                        .iter()
                        .filter(|(_, w)| !w.model.private_mode)
                        .map(|(k, _)| k.clone())
                        .collect()
                };
                for wid in &list {
                    if let Some(ws) = st.workspaces.get_mut(wid) {
                        ws.model.privacy_busy = false;
                        ws.model.message = if site_only {
                            "Site data cleared.".to_string()
                        } else {
                            "Browsing data cleared.".to_string()
                        };
                        if ws.model.tabs.is_empty() && !ws.model.quitting {
                            ws.model.new_tab(HOME_URL, false);
                        }
                        ws.save_browser_state();
                    }
                }
                list
            };
            for wid in wids {
                let active = ctrl
                    .state
                    .borrow()
                    .workspaces
                    .get(&wid)
                    .and_then(|w| w.model.active);
                if let Some(tid) = active {
                    ctrl.ensure_tab_attached(mtm_now, &wid, tid);
                }
                ctrl.notify_workspace(mtm_now, &wid);
            }
        });
    }

    fn show_browser_menu(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str) {
        let (window, bookmarks, economy, agent_enabled) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            (
                ws.window.clone(),
                ws.model.bookmarks.clone(),
                ws.model.economy,
                st.agent_enabled,
            )
        };
        let mut actions: HashMap<isize, (String, Value)> = HashMap::new();
        let mut tag = 1isize;
        let mut add = |label: &str, act: &str, val: Value, checked: bool| -> PopupSpec {
            let t = tag;
            tag += 1;
            actions.insert(t, (act.to_string(), val));
            PopupSpec::Item {
                tag: t,
                label: label.to_string(),
                enabled: true,
                checked,
            }
        };

        let bookmark_items: Vec<PopupSpec> = if bookmarks.is_empty() {
            vec![PopupSpec::Item {
                tag: 0,
                label: "No bookmarks yet".to_string(),
                enabled: false,
                checked: false,
            }]
        } else {
            bookmarks
                .iter()
                .map(|b| add(&b.title, "navigate", Value::String(b.url.clone()), false))
                .collect()
        };

        let mut specs = vec![
            add("New Tab", "new", Value::Null, false),
            add("New Window", "newWindow", Value::Null, false),
            add("New Private Window", "newPrivateWindow", Value::Null, false),
            add("Tab Groups", "sidebar", Value::Null, false),
            add("History", "history", Value::Null, false),
            add("Settings…", "settings", Value::Null, false),
            add("Open PDF…", "openPDF", Value::Null, false),
            add("Make Default Browser…", "makeDefault", Value::Null, false),
            add("Reopen Closed Tab", "reopen", Value::Null, false),
            PopupSpec::Separator,
            add(
                if agent_enabled {
                    "Agent Workspace · Enabled"
                } else {
                    "Agent Workspace · Off"
                },
                "agent",
                Value::Null,
                false,
            ),
        ];
        if agent_enabled {
            specs.push(add("Stop Agent Now", "stopAgent", Value::Null, false));
        }
        specs.extend([
            PopupSpec::Separator,
            add("Bookmark This Page", "bookmark", Value::Null, false),
            PopupSpec::Submenu {
                label: "Bookmarks".to_string(),
                items: bookmark_items,
            },
            add("Find in Page", "find", Value::Null, false),
            add("Downloads", "downloadList", Value::Null, false),
            PopupSpec::Submenu {
                label: "Privacy".to_string(),
                items: vec![
                    add(
                        "Revoke Current Tab Permissions…",
                        "revokePermissions",
                        Value::Null,
                        false,
                    ),
                    add("Clear Current Site Data…", "clearSiteData", Value::Null, false),
                    add("Clear All Browsing Data…", "clearData", Value::Null, false),
                ],
            },
            add("Check for Updates", "checkUpdates", Value::Null, false),
            PopupSpec::Submenu {
                label: "Page".to_string(),
                items: vec![
                    add("Zoom In", "zoomIn", Value::Null, false),
                    add("Zoom Out", "zoomOut", Value::Null, false),
                    add("Actual Size", "zoomReset", Value::Null, false),
                    add("Print", "print", Value::Null, false),
                    add("Save PDF", "savePDF", Value::Null, false),
                    add("Protect Tab from Unloading", "pin", Value::Null, false),
                ],
            },
            PopupSpec::Separator,
            add("Economy Mode", "economy", Value::Null, economy),
            add("Unload Inactive Tabs", "sleep", Value::Null, false),
            PopupSpec::Submenu {
                label: "Troubleshooting".to_string(),
                items: vec![
                    add("Recover Page", "recover", Value::Null, false),
                    add("Reload Without Cache", "retry", Value::Null, false),
                    add("Performance Snapshot", "performance", Value::Null, false),
                    add("Start Compatibility Capture", "capture", Value::Null, false),
                    add("Stop Compatibility Capture", "stopCapture", Value::Null, false),
                    add("Export Diagnostics", "diagnostics", Value::Null, false),
                ],
            },
        ]);

        if let Some(chosen) = show_popup_menu(mtm, &window, &specs)
            && let Some((act, val)) = actions.get(&chosen)
        {
            let _ = self.execute_browser_command(mtm, window_id, act, val.clone());
        }
    }

    fn show_all_tabs_menu(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str) {
        let (window, tabs, active) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let list: Vec<(u64, String)> = ws
                .model
                .visible_tabs()
                .into_iter()
                .map(|t| (t.id, t.title.clone()))
                .collect();
            (ws.window.clone(), list, ws.model.active)
        };
        let specs: Vec<PopupSpec> = tabs
            .iter()
            .map(|(id, title)| PopupSpec::Item {
                tag: *id as isize,
                label: if title.is_empty() {
                    "New tab".to_string()
                } else {
                    title.clone()
                },
                enabled: true,
                checked: Some(*id) == active,
            })
            .collect();
        if let Some(chosen) = show_popup_menu(mtm, &window, &specs) {
            self.select_tab(mtm, window_id, chosen as u64);
        }
    }

    fn show_tab_context_menu(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str, tab_id: u64) {
        let (window, info, groups) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let Some(tab) = ws.model.tab(tab_id) else {
                return;
            };
            (
                ws.window.clone(),
                (
                    tab.pinned,
                    tab.muted,
                    tab.group_id.clone(),
                    tab.closing || !tab.error.is_empty(),
                ),
                ws.model.groups.clone(),
            )
        };
        let (pinned, muted, current_group, can_force_close) = info;
        let mut group_items = Vec::new();
        let mut group_map = HashMap::new();
        for (idx, g) in groups.iter().enumerate() {
            let tag = 100 + idx as isize;
            group_map.insert(tag, g.id.clone());
            group_items.push(PopupSpec::Item {
                tag,
                label: g.name.clone(),
                enabled: true,
                checked: g.id == current_group,
            });
        }
        let specs = vec![
            PopupSpec::Item {
                tag: 1,
                label: if pinned { "Unpin Tab" } else { "Pin Tab" }.to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Submenu {
                label: "Move to Tab Group".to_string(),
                items: group_items,
            },
            PopupSpec::Item {
                tag: 2,
                label: "Duplicate Tab".to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Item {
                tag: 3,
                label: if muted { "Unmute Tab" } else { "Mute Tab" }.to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Item {
                tag: 4,
                label: "Move Tab Left".to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Item {
                tag: 5,
                label: "Move Tab Right".to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Separator,
            PopupSpec::Item {
                tag: 6,
                label: "Close Tab".to_string(),
                enabled: true,
                checked: false,
            },
            PopupSpec::Item {
                tag: 7,
                label: "Force Close Tab…".to_string(),
                enabled: can_force_close,
                checked: false,
            },
        ];
        if let Some(chosen) = show_popup_menu(mtm, &window, &specs) {
            match chosen {
                1 => {
                    let _ = self.execute_browser_command(mtm, window_id, "pinTab", json!(tab_id));
                }
                2 => {
                    let _ = self.execute_browser_command(mtm, window_id, "duplicate", json!(tab_id));
                }
                3 => {
                    let _ = self.execute_browser_command(mtm, window_id, "mute", json!(tab_id));
                }
                4 => {
                    let _ = self.execute_browser_command(mtm, window_id, "moveLeft", json!(tab_id));
                }
                5 => {
                    let _ = self.execute_browser_command(mtm, window_id, "moveRight", json!(tab_id));
                }
                6 => {
                    let _ = self.execute_browser_command(mtm, window_id, "close", json!(tab_id));
                }
                7 => {
                    let _ = self.execute_browser_command(mtm, window_id, "forceClose", json!(tab_id));
                }
                t if t >= 100 => {
                    if let Some(gid) = group_map.get(&t) {
                        let _ = self.execute_browser_command(
                            mtm,
                            window_id,
                            "moveToGroup",
                            json!({ "id": tab_id, "groupId": gid }),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn show_site_permissions_menu(self: &Rc<Self>, mtm: MainThreadMarker, window_id: &str) {
        let (window, tab_info) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return;
            };
            let info = ws.model.current_tab().and_then(|t| {
                https_origin(&t.url).map(|orig| {
                    (
                        t.id,
                        t.url.clone(),
                        orig,
                        ws.permission_grants
                            .allows(t.id, &t.url, "media", &t.url, &["video"]),
                        ws.permission_grants
                            .allows(t.id, &t.url, "media", &t.url, &["audio"]),
                    )
                })
            });
            (ws.window.clone(), info)
        };
        let Some((tid, url, orig, cam_ok, mic_ok)) = tab_info else {
            info_dialog(
                mtm,
                "Site permissions",
                "Open an HTTPS website to manage its permissions.",
            );
            return;
        };
        let specs = vec![
            PopupSpec::Item {
                tag: 0,
                label: orig.clone(),
                enabled: false,
                checked: false,
            },
            PopupSpec::Item {
                tag: 1,
                label: format!("Camera: {} — Allow…", if cam_ok { "Allowed" } else { "Ask" }),
                enabled: true,
                checked: cam_ok,
            },
            PopupSpec::Item {
                tag: 2,
                label: format!(
                    "Microphone: {} — Allow…",
                    if mic_ok { "Allowed" } else { "Ask" }
                ),
                enabled: true,
                checked: mic_ok,
            },
            PopupSpec::Separator,
            PopupSpec::Item {
                tag: 3,
                label: "Reset permissions and reload…".to_string(),
                enabled: true,
                checked: false,
            },
        ];
        if let Some(chosen) = show_popup_menu(mtm, &window, &specs) {
            match chosen {
                1 => {
                    self.request_site_media_permission(mtm, window_id, tid, &url, MediaKind::Camera);
                }
                2 => {
                    self.request_site_media_permission(
                        mtm,
                        window_id,
                        tid,
                        &url,
                        MediaKind::Microphone,
                    );
                }
                3 => {
                    let _ = self.execute_browser_command(
                        mtm,
                        window_id,
                        "revokePermissions",
                        Value::Null,
                    );
                }
                _ => {}
            }
        }
    }

    fn request_site_media_permission(
        &self,
        mtm: MainThreadMarker,
        window_id: &str,
        tab_id: u64,
        requesting_url: &str,
        kind: MediaKind,
    ) -> bool {
        let types: &[&str] = match kind {
            MediaKind::Camera => &["video"],
            MediaKind::Microphone => &["audio"],
            MediaKind::CameraAndMicrophone => &["audio", "video"],
        };
        let (top_url, already_allowed) = {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return false;
            };
            if ws.model.privacy_busy {
                return false;
            }
            let Some(tab) = ws.model.tab(tab_id) else {
                return false;
            };
            let allowed = ws
                .permission_grants
                .allows(tab_id, &tab.url, "media", requesting_url, types);
            (tab.url.clone(), allowed)
        };
        let Some(requester) = https_origin(requesting_url) else {
            return false;
        };
        let Some(top) = https_origin(&top_url) else {
            return false;
        };

        if !already_allowed {
            let label = match kind {
                MediaKind::Camera => "camera",
                MediaKind::Microphone => "microphone",
                MediaKind::CameraAndMicrophone => "microphone and camera",
            };
            if !confirm_dialog(
                mtm,
                &format!("{requester} wants to use your {label}"),
                &format!(
                    "Top-level site: {top}. Access applies only to this tab. Manage or revoke it with the Site permissions button beside the address bar."
                ),
                "Allow for this tab",
                "Deny",
                false,
            ) {
                return false;
            }
        }

        let need_audio = types.contains(&"audio");
        let need_video = types.contains(&"video");
        if !crate::macos::ensure_native_media_access(need_audio, need_video) {
            info_dialog(
                mtm,
                "Camera or microphone access is blocked by macOS",
                "Open System Settings (System Preferences on macOS 12) > Privacy & Security > Camera or Microphone and enable Genseng. Quit and reopen Genseng, then try again.",
            );
            return false;
        }

        let mut st = self.state.borrow_mut();
        if let Some(ws) = st.workspaces.get_mut(window_id) {
            ws.permission_grants
                .grant(tab_id, &top_url, "media", requesting_url, types);
            if let Some(tab) = ws.model.tab_mut(tab_id) {
                tab.media_granted = true;
            }
            ws.capture.record_permission(tab_id, now_epoch_ms(), "media", true);
        }
        true
    }

    fn on_window_should_close(&self, mtm: MainThreadMarker, window_id: &str) -> bool {
        let is_secondary = self
            .state
            .borrow()
            .workspaces
            .get(window_id)
            .is_some_and(|w| w.model.secondary);
        if !is_secondary {
            if self.request_quit(mtm) {
                NSApplication::sharedApplication(mtm).terminate(None);
                true
            } else {
                false
            }
        } else {
            let is_private = self
                .state
                .borrow()
                .workspaces
                .get(window_id)
                .is_some_and(|w| w.model.private_mode);
            let ok = confirm_dialog(
                mtm,
                if is_private {
                    "Close private window?"
                } else {
                    "Close this window?"
                },
                "Unsaved page content will be lost. Downloaded files remain on disk.",
                "Close",
                "Cancel",
                false,
            );
            if ok && let Some(ws) = self.state.borrow_mut().workspaces.get_mut(window_id) {
                ws.closing_workspace = true;
                ws.save_browser_state();
                if let Some(path) = &ws.browser_state_path {
                    let _ = fs::remove_file(path);
                }
            }
            ok
        }
    }

    fn on_window_will_close(&self, mtm: MainThreadMarker, window_id: &str) {
        let removed_ws = self.state.borrow_mut().workspaces.remove(window_id);
        if let Some(mut ws) = removed_ws {
            ws.save_window_bounds();
            let mut st = self.state.borrow_mut();
            let mut vids = vec![ws.chrome_view.view_id];
            let mut detach_views = Vec::new();
            let mut close_windows = Vec::new();
            for (_, v) in ws.tab_views.drain() {
                vids.push(v.view_id);
                detach_views.push(v);
            }
            for (_, p) in ws.popups.drain() {
                vids.push(p.webview.view_id);
                close_windows.push(p.window);
                detach_views.push(p.webview);
            }
            for (_, d) in ws.docs.drain() {
                vids.push(d.webview.view_id);
                close_windows.push(d.window);
                detach_views.push(d.webview);
            }
            if let Some(dl) = ws.downloads_panel.take() {
                vids.push(dl.webview.view_id);
                close_windows.push(dl.window);
                detach_views.push(dl.webview);
            }
            detach_views.push(ws.chrome_view);
            for vid in vids {
                st.view_roles.remove(&vid);
            }
            let private_store = if ws.model.private_mode {
                Some(ws.data_store)
            } else {
                None
            };
            drop(st);
            for w in close_windows {
                w.close();
            }
            for v in detach_views {
                v.close_and_detach();
            }
            if let Some(store) = private_store {
                clear_website_data(mtm, &store, None, || {});
            }
        }
    }

    fn request_quit(&self, mtm: MainThreadMarker) -> bool {
        {
            let mut st = self.state.borrow_mut();
            if st.quit_guard.approved {
                return true;
            }
            if st.quit_guard.in_flight {
                return false;
            }
            st.quit_guard.in_flight = true;
        }
        let pending = self.state.borrow().shared_downloads.pending_count();
        let pending_note = if pending > 0 {
            format!(" {pending} unfinished download(s) will stop.")
        } else {
            String::new()
        };
        let allowed = confirm_dialog(
            mtm,
            "Quit Genseng?",
            &format!(
                "All browser windows will close. Normal-window addresses are restored next time; private windows are not saved. Unsaved page content and the temporary agent session will be lost.{pending_note}"
            ),
            "Quit",
            "Cancel",
            false,
        );
        {
            let mut st = self.state.borrow_mut();
            st.quit_guard.in_flight = false;
            if allowed {
                st.quit_guard.approved = true;
                st.shared_downloads.persist();
                for ws in st.workspaces.values_mut() {
                    ws.model.quitting = true;
                    ws.save_browser_state();
                    ws.save_window_bounds();
                }
            }
        }
        if allowed {
            let agent_opt = self.agent.borrow().clone();
            if let Some(agent) = agent_opt {
                agent.stop(mtm);
            }
        }
        allowed
    }

    pub(crate) fn primary_window_id(&self) -> String {
        self.state.borrow().primary_window_id.clone()
    }

    pub(crate) fn set_test_environment(&self, downloads_dir: Option<PathBuf>, record_shell_ops: bool) {
        let mut st = self.state.borrow_mut();
        st.downloads_dir_override = downloads_dir;
        st.test_shell_ops = if record_shell_ops {
            Some(Vec::new())
        } else {
            None
        };
    }

    pub(crate) fn take_test_shell_ops(&self) -> Vec<(String, PathBuf)> {
        self.state
            .borrow_mut()
            .test_shell_ops
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub(crate) fn workspace_snapshot(&self, window_id: &str) -> Option<Value> {
        let st = self.state.borrow();
        let ws = st.workspaces.get(window_id)?;
        let tabs: Vec<Value> = ws
            .model
            .tabs
            .iter()
            .map(|t| {
                let view = ws.tab_views.get(&t.id);
                json!({
                    "id": t.id,
                    "url": t.url,
                    "title": t.title,
                    "pinned": t.pinned,
                    "live": t.live,
                    "loading": t.loading,
                    "closing": t.closing,
                    "edited": t.edited,
                    "error": t.error,
                    "hasView": view.is_some(),
                    "viewId": view.map(|v| v.view_id),
                    "viewUrl": view.map(|v| v.current_url()),
                    "viewLoading": view.is_some_and(|v| v.is_loading()),
                })
            })
            .collect();
        let bookmarks: Vec<Value> = ws
            .model
            .bookmarks
            .iter()
            .map(|b| json!({ "url": b.url, "title": b.title }))
            .collect();
        let capture = ws.capture.snapshot(now_epoch_ms());
        let capture_json = serde_json::to_string(&capture).unwrap_or_default();
        Some(json!({
            "tabs": tabs,
            "active": ws.model.active,
            "bookmarks": bookmarks,
            "economy": ws.model.economy,
            "hasDownloadsWindow": ws.downloads_panel.is_some(),
            "captureEvents": capture.events,
            "captureJson": capture_json,
            "agentEnabled": self.agent.borrow().as_ref().is_some_and(|a| a.enabled()),
        }))
    }

    pub(crate) fn tab_eval_js_sync(&self, window_id: &str, tab_id: u64, script: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        {
            let st = self.state.borrow();
            let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
            let view = ws.tab_views.get(&tab_id).ok_or("tab unloaded")?;
            view.eval_page_js(script, move |res| {
                let _ = tx.send(res);
            });
        }
        pump_until(&rx, Duration::from_secs(10))?
    }

    pub(crate) fn tab_load_url_sync(&self, window_id: &str, tab_id: u64, url: &str) -> Result<(), String> {
        let st = self.state.borrow();
        let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
        let view = ws.tab_views.get(&tab_id).ok_or("tab unloaded")?;
        view.load_url(url);
        Ok(())
    }

    pub(crate) fn tab_download_url(&self, window_id: &str, tab_id: u64, url: &str) -> Result<(), String> {
        let st = self.state.borrow();
        let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
        let view = ws.tab_views.get(&tab_id).ok_or("tab unloaded")?;
        view.start_download_url(url);
        Ok(())
    }

    pub(crate) fn tab_mark_edited(&self, window_id: &str, tab_id: u64, edited: bool) {
        let mut st = self.state.borrow_mut();
        if let Some(ws) = st.workspaces.get_mut(window_id)
            && let Some(tab) = ws.model.tab_mut(tab_id)
        {
            tab.edited = edited;
        }
    }

    pub(crate) fn chrome_eval_js_sync(&self, window_id: &str, script: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        {
            let st = self.state.borrow();
            let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
            ws.chrome_view.eval_page_js(script, move |res| {
                let _ = tx.send(res);
            });
        }
        pump_until(&rx, Duration::from_secs(10))?
    }

    pub(crate) fn downloads_eval_js_sync(&self, window_id: &str, script: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        {
            let st = self.state.borrow();
            let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
            let panel = ws.downloads_panel.as_ref().ok_or("downloads window closed")?;
            if panel.webview.is_loading() {
                return Err("downloads loading".to_string());
            }
            panel.webview.eval_page_js(script, move |res| {
                let _ = tx.send(res);
            });
        }
        pump_until(&rx, Duration::from_secs(10))?
    }

    pub(crate) fn close_downloads_panel(&self, window_id: &str) {
        let panel_opt = self
            .state
            .borrow_mut()
            .workspaces
            .get_mut(window_id)
            .and_then(|ws| ws.downloads_panel.take());
        if let Some(panel) = panel_opt {
            self.state.borrow_mut().view_roles.remove(&panel.webview.view_id);
            panel.webview.close_and_detach();
            panel.window.setDelegate(None);
            panel.window.close();
        }
    }

    pub(crate) fn get_workspace_cookies_sync(&self, window_id: &str) -> Vec<(String, String, String)> {
        let (tx, rx) = mpsc::channel();
        {
            let st = self.state.borrow();
            let Some(ws) = st.workspaces.get(window_id) else {
                return Vec::new();
            };
            get_store_cookies(&ws.data_store, move |cookies| {
                let _ = tx.send(cookies);
            });
        }
        pump_until(&rx, Duration::from_secs(5)).unwrap_or_default()
    }

    pub(crate) fn downloads_snapshot(&self) -> Vec<(genseng_core::DownloadItemView, Option<String>)> {
        let st = self.state.borrow();
        st.shared_downloads
            .snapshot()
            .into_iter()
            .map(|item| {
                let p = st
                    .shared_downloads
                    .find(&item.id)
                    .and_then(|e| e.record.path.clone());
                (item, p)
            })
            .collect()
    }

    pub(crate) fn export_active_pdf_sync(&self, mtm: MainThreadMarker, window_id: &str) -> Result<Vec<u8>, String> {
        let (tx, rx) = mpsc::channel();
        {
            let st = self.state.borrow();
            let ws = st.workspaces.get(window_id).ok_or("missing workspace")?;
            let tid = ws.model.active.ok_or("no active tab")?;
            let view = ws.tab_views.get(&tid).ok_or("tab unloaded")?;
            view.export_pdf(mtm, move |res| {
                let _ = tx.send(res);
            });
        }
        pump_until(&rx, Duration::from_secs(15))?
    }

    pub(crate) fn open_local_pdf_for_test(
        self: &Rc<Self>,
        mtm: MainThreadMarker,
        window_id: &str,
        path: &Path,
    ) -> Result<(), String> {
        self.open_local_pdf(mtm, window_id, &path.to_string_lossy())
    }

    pub(crate) fn agent_controller(&self) -> Option<Rc<AgentWorkspaceController>> {
        self.agent.borrow().clone()
    }

    pub(crate) fn prepare_exit(&self, mtm: MainThreadMarker) {
        let agent_opt = self.agent.borrow().clone();
        if let Some(agent) = agent_opt {
            agent.stop(mtm);
        }
        let mut st = self.state.borrow_mut();
        for ws in st.workspaces.values_mut() {
            ws.save_browser_state();
            ws.save_window_bounds();
        }
    }
}

struct WorkspaceCallbacks {
    controller: Rc<GensengController>,
}

impl EngineCallbacks for WorkspaceCallbacks {
    fn resolve_scheme_asset(&self, url: &str) -> Option<SchemeAsset> {
        resolve_ui_asset(url)
    }

    fn decide_navigation(&self, view_id: u64, info: NavigationActionInfo) -> NavigationDecision {
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        let Some(role) = role else {
            return NavigationDecision::Cancel;
        };
        if info.is_download_attr {
            return NavigationDecision::Download;
        }
        match role {
            ViewRole::Chrome { .. } => {
                if info.target_url == CHROME_URL {
                    NavigationDecision::Allow
                } else {
                    NavigationDecision::Cancel
                }
            }
            ViewRole::Downloads { .. } => {
                if info.target_url == DOWNLOADS_UI_URL {
                    NavigationDecision::Allow
                } else {
                    NavigationDecision::Cancel
                }
            }
            ViewRole::Document { doc_url, .. } => {
                if info.target_url == doc_url {
                    NavigationDecision::Allow
                } else {
                    if let Some(mtm) = MainThreadMarker::new() {
                        self.controller.enqueue_open_url(mtm, &info.target_url);
                    }
                    NavigationDecision::Cancel
                }
            }
            ViewRole::Tab { window_id, .. } | ViewRole::Popup { window_id, .. } => {
                if info.target_url == HOME_UI_URL {
                    return NavigationDecision::Allow;
                }
                let src = if info.source_url == HOME_UI_URL {
                    "https://genseng.local/"
                } else {
                    &info.source_url
                };
                if can_navigate(&info.target_url, src) {
                    return NavigationDecision::Allow;
                }
                let st = self.controller.state.borrow();
                if let Some(ws) = st.workspaces.get(&window_id)
                    && (ws.pdf_allowlist.accepts(&info.target_url)
                        || ws.pdf_allowlist.can_navigate(&info.target_url, &info.source_url))
                {
                    return NavigationDecision::Allow;
                }
                NavigationDecision::Cancel
            }
        }
    }

    fn decide_response(&self, view_id: u64, info: ResponseActionInfo) -> bool {
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            let mut st = self.controller.state.borrow_mut();
            if let Some(ws) = st.workspaces.get_mut(&window_id) {
                ws.capture.record_request(
                    tab_id,
                    now_epoch_ms(),
                    &info.url,
                    "GET",
                    if info.is_main_frame {
                        "mainFrame"
                    } else {
                        "subFrame"
                    },
                    info.status_code,
                    info.grpc_status,
                    None,
                );
            }
        }
        !info.can_show_mime_type
    }

    fn create_child_webview(
        &self,
        parent_view_id: u64,
        info: NavigationActionInfo,
        hints: WindowFeatureHints,
        config: &WKWebViewConfiguration,
    ) -> Option<Retained<WKWebView>> {
        let mtm = MainThreadMarker::new()?;
        let role = self.controller.state.borrow().view_roles.get(&parent_view_id).cloned()?;
        let window_id = match role {
            ViewRole::Tab { window_id, .. } | ViewRole::Popup { window_id, .. } => window_id,
            ViewRole::Document { .. } => {
                self.controller.enqueue_open_url(mtm, &info.target_url);
                return None;
            }
            _ => return None,
        };
        let target = opening_target(
            &info.target_url,
            &info.source_url,
            info.is_background,
            &info.features,
        );
        if target == OpeningTarget::Deny {
            return None;
        }
        if target == OpeningTarget::Popup {
            let can_open = self
                .controller
                .state
                .borrow()
                .workspaces
                .get(&window_id)
                .is_some_and(|w| !w.model.privacy_busy && w.popups.len() < 6);
            if !can_open {
                return None;
            }
            let view_id = self.controller.alloc_view_id();
            let callbacks = Rc::new(WorkspaceCallbacks {
                controller: Rc::clone(&self.controller),
            });
            let engine_view =
                EngineWebView::from_existing_configuration(mtm, view_id, config, callbacks);
            let wv_ret = engine_view.webview.clone();
            let w = hints.width.unwrap_or(960.0).clamp(320.0, 1440.0);
            let h = hints.height.unwrap_or(720.0).clamp(240.0, 960.0);
            let rect = CGRect::new(
                CGPoint::new(hints.x.unwrap_or(180.0), hints.y.unwrap_or(140.0)),
                CGSize::new(w, h),
            );
            let style = NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable;
            let win = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    rect,
                    style,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            win.setTitle(&NSString::from_str("Genseng"));
            unsafe { win.setReleasedWhenClosed(false) };
            let ctrl_close = Rc::clone(&self.controller);
            let wid_close = window_id.clone();
            let win_del = WorkspaceWindowDelegate::new(
                mtm,
                Rc::new(|| {}),
                Rc::new(|| {}),
                Rc::new(|| true),
                Rc::new(move || {
                    let pop_opt = {
                        let mut st = ctrl_close.state.borrow_mut();
                        st.view_roles.remove(&view_id);
                        st.workspaces
                            .get_mut(&wid_close)
                            .and_then(|ws| ws.popups.remove(&view_id))
                    };
                    if let Some(pop) = pop_opt {
                        pop.webview.close_and_detach();
                    }
                }),
            );
            win.setDelegate(Some(ProtocolObject::from_ref(&*win_del)));
            if let Some(content) = win.contentView() {
                let b = content.bounds();
                engine_view.set_frame(0.0, 0.0, b.size.width, b.size.height);
                engine_view.webview.setAutoresizingMask(
                    NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewHeightSizable,
                );
                content.addSubview(&engine_view.webview);
            }
            win.makeKeyAndOrderFront(None);
            let mut st = self.controller.state.borrow_mut();
            st.view_roles.insert(
                view_id,
                ViewRole::Popup {
                    window_id: window_id.clone(),
                    view_id,
                },
            );
            if let Some(ws) = st.workspaces.get_mut(&window_id) {
                ws.popups.insert(
                    view_id,
                    ChildWindow {
                        window: win,
                        webview: engine_view,
                        _win_delegate: win_del,
                    },
                );
            }
            return Some(wv_ret);
        }

        // Open as new tab (active or background), preserving WebKit's opener configuration.
        let view_id = self.controller.alloc_view_id();
        let callbacks = Rc::new(WorkspaceCallbacks {
            controller: Rc::clone(&self.controller),
        });
        let engine_view =
            EngineWebView::from_existing_configuration(mtm, view_id, config, callbacks);
        let wv_ret = engine_view.webview.clone();
        let tab_id = {
            let mut st = self.controller.state.borrow_mut();
            let ws = st.workspaces.get_mut(&window_id)?;
            ws.model.serial += 1;
            let tid = ws.model.serial;
            let mut tab = TabModel::new(tid, info.target_url.clone(), ws.model.active_group.clone());
            tab.live = true;
            ws.model.tabs.push(tab);
            ws.tab_views.insert(tid, engine_view);
            if target != OpeningTarget::Background {
                ws.model.select_tab(tid);
            }
            ws.save_browser_state();
            st.view_roles.insert(
                view_id,
                ViewRole::Tab {
                    window_id: window_id.clone(),
                    tab_id: tid,
                },
            );
            tid
        };
        if target != OpeningTarget::Background {
            self.controller.ensure_tab_attached(mtm, &window_id, tab_id);
        }
        self.controller.notify_workspace(mtm, &window_id);
        Some(wv_ret)
    }

    fn on_did_close(&self, view_id: u64) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        match role {
            Some(ViewRole::Tab { window_id, tab_id }) => {
                self.controller.close_tab(mtm, &window_id, tab_id, true);
            }
            Some(ViewRole::Popup { window_id, view_id }) => {
                let pop_opt = {
                    let mut st = self.controller.state.borrow_mut();
                    st.view_roles.remove(&view_id);
                    st.workspaces
                        .get_mut(&window_id)
                        .and_then(|ws| ws.popups.remove(&view_id))
                };
                if let Some(pop) = pop_opt {
                    pop.window.close();
                    pop.webview.close_and_detach();
                }
            }
            _ => {}
        }
    }

    fn on_did_start_navigation(&self, view_id: u64, url: String) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            {
                let mut st = self.controller.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(&window_id)
                    && let Some(tab) = ws.model.tab_mut(tab_id)
                {
                    tab.loading = true;
                    tab.error.clear();
                    let logical = if url == HOME_UI_URL { HOME_URL } else { &url };
                    let prev = tab.url.clone();
                    tab.start_favicon_navigation(logical, &prev);
                }
            }
            self.controller.notify_workspace(mtm, &window_id);
        }
    }

    fn on_did_redirect(&self, view_id: u64, url: String) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            {
                let mut st = self.controller.state.borrow_mut();
                if let Some(ws) = st.workspaces.get_mut(&window_id)
                    && let Some(tab) = ws.model.tab_mut(tab_id)
                {
                    let prev = tab.url.clone();
                    tab.start_favicon_navigation(&url, &prev);
                }
            }
            self.controller.notify_workspace(mtm, &window_id);
        }
    }

    fn on_did_commit(&self, view_id: u64, url: String, title: String) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            let logical_url = if url == HOME_UI_URL {
                HOME_URL.to_string()
            } else {
                url
            };
            {
                let mut st = self.controller.state.borrow_mut();
                let is_private = st
                    .workspaces
                    .get(&window_id)
                    .is_some_and(|w| w.model.private_mode);
                if !is_private {
                    st.shared_history.visit(&logical_url, &title);
                }
                if let Some(ws) = st.workspaces.get_mut(&window_id) {
                    if let Some(tab) = ws.model.tab_mut(tab_id) {
                        if is_web_url(&logical_url)
                            || ws.pdf_allowlist.accepts(&logical_url)
                            || logical_url == HOME_URL
                        {
                            tab.url = logical_url;
                        }
                        if !title.trim().is_empty() {
                            tab.title = title;
                        } else if tab.url == HOME_URL {
                            tab.title = "New tab".to_string();
                        }
                    }
                    ws.save_browser_state();
                }
            }
            self.controller.notify_workspace(mtm, &window_id);
        }
    }

    fn on_did_finish(
        &self,
        view_id: u64,
        url: String,
        title: String,
        can_go_back: bool,
        can_go_forward: bool,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        match role {
            Some(ViewRole::Chrome { window_id }) | Some(ViewRole::Downloads { window_id }) => {
                self.controller.notify_workspace(mtm, &window_id);
            }
            Some(ViewRole::Tab { window_id, tab_id }) => {
                let logical_url = if url == HOME_UI_URL {
                    HOME_URL.to_string()
                } else {
                    url
                };
                {
                    let mut st = self.controller.state.borrow_mut();
                    let is_private = st
                        .workspaces
                        .get(&window_id)
                        .is_some_and(|w| w.model.private_mode);
                    if !is_private && !title.is_empty() {
                        st.shared_history.update_title(&logical_url, &title);
                    }
                    if let Some(ws) = st.workspaces.get_mut(&window_id) {
                        if let Some(tab) = ws.model.tab_mut(tab_id) {
                            tab.loading = false;
                            tab.can_go_back = can_go_back;
                            tab.can_go_forward = can_go_forward;
                            if is_web_url(&logical_url)
                                || ws.pdf_allowlist.accepts(&logical_url)
                                || logical_url == HOME_URL
                            {
                                tab.url = logical_url;
                            }
                            if !title.trim().is_empty() {
                                tab.title = title;
                            } else if tab.url == HOME_URL {
                                tab.title = "New tab".to_string();
                            }
                        }
                        ws.save_browser_state();
                    }
                }
                self.controller.notify_workspace(mtm, &window_id);
            }
            _ => {}
        }
    }

    fn on_did_fail(&self, view_id: u64, url: String, code: isize, description: String) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if code == -999 {
            return; // NSURLErrorCancelled
        }
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            {
                let mut st = self.controller.state.borrow_mut();
                st.stability.push(StabilityEvent {
                    time: now_epoch_ms().to_string(),
                    kind: "load-failed".to_string(),
                    tab_id: Some(tab_id),
                    origin: https_origin(&url).unwrap_or_else(|| "home".to_string()),
                    reason: None,
                    code: Some(code as i64),
                    exit_code: None,
                });
                if let Some(ws) = st.workspaces.get_mut(&window_id) {
                    if let Some(tab) = ws.model.tab_mut(tab_id) {
                        tab.loading = false;
                        tab.error = format!("{description} ({code})");
                    }
                    ws.model.message = format!("Load failed: {description} ({code})");
                }
            }
            self.controller.notify_workspace(mtm, &window_id);
        }
    }

    fn on_process_terminated(&self, view_id: u64) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            {
                let mut st = self.state_mut_ref();
                let url = st
                    .workspaces
                    .get(&window_id)
                    .and_then(|w| w.model.tab(tab_id))
                    .map(|t| t.url.clone())
                    .unwrap_or_default();
                st.stability.push(StabilityEvent {
                    time: now_epoch_ms().to_string(),
                    kind: "page-process-gone".to_string(),
                    tab_id: Some(tab_id),
                    origin: https_origin(&url).unwrap_or_else(|| "home".to_string()),
                    reason: Some("terminated".to_string()),
                    code: None,
                    exit_code: None,
                });
                if let Some(ws) = st.workspaces.get_mut(&window_id) {
                    if let Some(tab) = ws.model.tab_mut(tab_id) {
                        tab.loading = false;
                        tab.error =
                            "Page process stopped: terminated. Reload this tab.".to_string();
                    }
                    ws.model.message = "Page process stopped: terminated".to_string();
                }
            }
            self.controller.notify_workspace(mtm, &window_id);
        }
    }

    fn on_script_message(
        &self,
        view_id: u64,
        channel: String,
        body: String,
    ) -> Result<String, String> {
        let mtm = MainThreadMarker::new().ok_or("Main thread unavailable")?;
        let role = self
            .controller
            .state
            .borrow()
            .view_roles
            .get(&view_id)
            .cloned()
            .ok_or("Unknown sender")?;
        let payload: Value = serde_json::from_str(&body).map_err(|_| "Invalid message".to_string())?;

        if channel == "gensengMeta" {
            if let ViewRole::Tab { window_id, tab_id } = role {
                let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let mut changed = false;
                {
                    let mut st = self.controller.state.borrow_mut();
                    if let Some(ws) = st.workspaces.get_mut(&window_id)
                        && let Some(tab) = ws.model.tab_mut(tab_id)
                    {
                        if kind == "edited" {
                            tab.edited = true;
                        } else if kind == "favicons"
                            && let Some(arr) = payload.get("icons").and_then(|v| v.as_array())
                        {
                            let icons: Vec<String> = arr
                                .iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect();
                            let page_url = payload
                                .get("url")
                                .and_then(|v| v.as_str())
                                .unwrap_or(&tab.url)
                                .to_string();
                            changed = tab.update_favicon(&icons, &page_url);
                            if changed {
                                ws.save_browser_state();
                            }
                        }
                    }
                }
                if changed {
                    self.controller.notify_workspace(mtm, &window_id);
                }
            }
            return Ok("{}".to_string());
        }

        if channel != "genseng" {
            return Err("Untrusted channel".to_string());
        }

        let scope = payload.get("scope").and_then(|v| v.as_str()).unwrap_or("");
        match (role, scope) {
            (ViewRole::Chrome { window_id }, "chrome") => {
                let action = payload
                    .get("action")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing action")?;
                let value = payload.get("value").cloned().unwrap_or(Value::Null);
                let result = self
                    .controller
                    .execute_browser_command(mtm, &window_id, action, value)?;
                Ok(serde_json::to_string(&result).unwrap_or_else(|_| "true".to_string()))
            }
            (ViewRole::Downloads { window_id }, "downloads") => {
                let action = payload
                    .get("action")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing action")?;
                let id = payload.get("id").and_then(|v| v.as_str());
                let result = self
                    .controller
                    .execute_download_command(mtm, &window_id, action, id);
                Ok(serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string()))
            }
            _ => Err("Untrusted browser command".to_string()),
        }
    }

    fn on_media_permission(&self, view_id: u64, origin_url: String, kind: MediaKind) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned();
        if let Some(ViewRole::Tab { window_id, tab_id }) = role {
            self.controller
                .request_site_media_permission(mtm, &window_id, tab_id, &origin_url, kind)
        } else {
            false
        }
    }

    fn on_open_file_panel(
        &self,
        _view_id: u64,
        multiple: bool,
        directories: bool,
    ) -> Vec<PathBuf> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Vec::new();
        };
        genseng_engine::default_open_panel(mtm, multiple, directories)
    }

    fn on_js_alert(&self, _view_id: u64, message: String) {
        if let Some(mtm) = MainThreadMarker::new() {
            info_dialog(mtm, "Page Alert", &message);
        }
    }

    fn on_js_confirm(&self, _view_id: u64, message: String) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        confirm_dialog(mtm, "Confirm", &message, "OK", "Cancel", false)
    }

    fn on_js_prompt(&self, _view_id: u64, prompt: String, default_text: String) -> Option<String> {
        let mtm = MainThreadMarker::new()?;
        prompt_text_dialog(mtm, &prompt, &default_text)
    }

    fn on_download_decide_destination(
        &self,
        download_id: u64,
        view_id: u64,
        suggested_filename: String,
        total_bytes: u64,
        download: Retained<WKDownload>,
    ) -> Option<PathBuf> {
        if let Some(existing) = self.controller.state.borrow().active_downloads.get(&download_id) {
            return Some(existing.dest_path.clone());
        }
        let role = self.controller.state.borrow().view_roles.get(&view_id).cloned()?;
        let (window_id, tab_id) = match role {
            ViewRole::Tab { window_id, tab_id } => (window_id, Some(tab_id)),
            ViewRole::Popup { window_id, .. } => (window_id, None),
            _ => return None,
        };
        let dest = unique_download_path(&self.controller.downloads_dir_for(), &suggested_filename);
        {
            let mut st = self.controller.state.borrow_mut();
            let rec_id = st
                .shared_downloads
                .begin_download(suggested_filename, tab_id, total_bytes);
            st.download_by_record.insert(rec_id.clone(), download_id);
            st.active_downloads.insert(
                download_id,
                ActiveDownload {
                    download,
                    owner_view_id: view_id,
                    window_id: window_id.clone(),
                    record_id: rec_id,
                    dest_path: dest.clone(),
                    resume_data: None,
                    stop_intent: None,
                },
            );
        }
        if let Some(mtm) = MainThreadMarker::new() {
            self.controller.notify_all(mtm);
        }
        Some(dest)
    }

    fn on_download_finished(
        &self,
        download_id: u64,
        error: Option<String>,
        resume_data: Option<Vec<u8>>,
    ) {
        {
            let mut st = self.controller.state.borrow_mut();
            if let Some(active) = st.active_downloads.remove(&download_id) {
                st.download_by_record.remove(&active.record_id);
                let (completed, total) = download_progress(&active.download);
                let cur_bytes = st
                    .shared_downloads
                    .find(&active.record_id)
                    .map(|e| e.record.bytes.max(completed))
                    .unwrap_or(completed);
                let cur_total = st
                    .shared_downloads
                    .find(&active.record_id)
                    .map(|e| e.record.total.max(total))
                    .unwrap_or(total);
                match active.stop_intent {
                    Some(DownloadStopIntent::Pause) => {
                        let data = resume_data.or(active.resume_data);
                        let has_resume = data.is_some();
                        if let Some(bytes_vec) = data {
                            st.paused_downloads.insert(
                                active.record_id.clone(),
                                PausedDownload {
                                    owner_view_id: active.owner_view_id,
                                    window_id: active.window_id,
                                    dest_path: active.dest_path,
                                    resume_data: bytes_vec,
                                },
                            );
                        }
                        st.shared_downloads.update_progress(
                            &active.record_id,
                            cur_bytes,
                            cur_total,
                            DownloadState::Paused,
                            has_resume,
                        );
                    }
                    Some(DownloadStopIntent::Cancel) => {
                        st.paused_downloads.remove(&active.record_id);
                        st.shared_downloads.finish_download(
                            &active.record_id,
                            DownloadState::Cancelled,
                            None,
                        );
                    }
                    None => {
                        st.shared_downloads.update_progress(
                            &active.record_id,
                            cur_bytes,
                            cur_total,
                            if error.is_some() {
                                DownloadState::Interrupted
                            } else {
                                DownloadState::Completed
                            },
                            resume_data.is_some(),
                        );
                        if error.is_some() {
                            if let Some(bytes_vec) = resume_data {
                                st.paused_downloads.insert(
                                    active.record_id.clone(),
                                    PausedDownload {
                                        owner_view_id: active.owner_view_id,
                                        window_id: active.window_id,
                                        dest_path: active.dest_path,
                                        resume_data: bytes_vec,
                                    },
                                );
                            }
                            st.shared_downloads.finish_download(
                                &active.record_id,
                                DownloadState::Interrupted,
                                None,
                            );
                        } else {
                            st.paused_downloads.remove(&active.record_id);
                            st.shared_downloads.finish_download(
                                &active.record_id,
                                DownloadState::Completed,
                                Some(active.dest_path),
                            );
                        }
                    }
                }
            }
        }
        if let Some(mtm) = MainThreadMarker::new() {
            self.controller.notify_all(mtm);
        }
    }
}

impl WorkspaceCallbacks {
    fn state_mut_ref(&self) -> std::cell::RefMut<'_, SharedAppState> {
        self.controller.state.borrow_mut()
    }
}

pub fn build_application_menu(
    mtm: MainThreadMarker,
    delegate: &GensengAppDelegate,
    menu_actions: &Rc<RefCell<HashMap<isize, &'static str>>>,
) -> Retained<NSMenu> {
    let target_obj: &AnyObject = delegate;
    let main_menu = NSMenu::new(mtm);
    let mut next_tag = 1isize;

    let mut action_item = |title: &str, action: &'static str, key: &str, mods: NSEventModifierFlags| -> Retained<NSMenuItem> {
        let tag = next_tag;
        next_tag += 1;
        menu_actions.borrow_mut().insert(tag, action);
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel!(handleMenuAction:)),
                &NSString::from_str(key),
            )
        };
        item.setTag(tag);
        item.setKeyEquivalentModifierMask(mods);
        unsafe { item.setTarget(Some(target_obj)) };
        item
    };

    let std_item = |title: &str, sel_ref: objc2::runtime::Sel, key: &str, mods: NSEventModifierFlags| -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel_ref),
                &NSString::from_str(key),
            )
        };
        item.setKeyEquivalentModifierMask(mods);
        item
    };

    let cmd = NSEventModifierFlags::Command;
    let cmd_shift = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    let ctrl = NSEventModifierFlags::Control;
    let ctrl_shift = NSEventModifierFlags::Control | NSEventModifierFlags::Shift;
    let ctrl_cmd = NSEventModifierFlags::Control | NSEventModifierFlags::Command;

    let add_submenu = |label: &str, items: Vec<Retained<NSMenuItem>>| {
        let top = NSMenuItem::new(mtm);
        let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(label));
        for it in items {
            sub.addItem(&it);
        }
        top.setSubmenu(Some(&sub));
        main_menu.addItem(&top);
    };

    add_submenu(
        "Genseng",
        vec![
            std_item("About Genseng", sel!(orderFrontStandardAboutPanel:), "", NSEventModifierFlags::empty()),
            action_item("Settings…", "settings", ",", cmd),
            action_item("Make Default Browser…", "makeDefault", "", NSEventModifierFlags::empty()),
            action_item("Default Browser Status", "defaultStatus", "", NSEventModifierFlags::empty()),
            action_item("Check for Updates…", "checkUpdates", "", NSEventModifierFlags::empty()),
            NSMenuItem::separatorItem(mtm),
            std_item("Hide Genseng", sel!(hide:), "h", cmd),
            std_item("Quit Genseng", sel!(terminate:), "q", cmd),
        ],
    );

    add_submenu(
        "File",
        vec![
            action_item("New Window", "newWindow", "n", cmd),
            action_item("New Private Window", "newPrivateWindow", "N", cmd_shift),
            action_item("Open PDF…", "openPDF", "o", cmd),
            action_item("New Tab", "new", "t", cmd),
            action_item("Close Tab", "close", "w", cmd),
            action_item("Reopen Closed Tab", "reopen", "T", cmd_shift),
            action_item("Print…", "print", "p", cmd),
            action_item("Save Page as PDF…", "savePDF", "", NSEventModifierFlags::empty()),
            action_item("Export Diagnostics", "diagnostics", "", NSEventModifierFlags::empty()),
        ],
    );

    add_submenu(
        "Edit",
        vec![
            std_item("Undo", sel!(undo:), "z", cmd),
            std_item("Redo", sel!(redo:), "Z", cmd_shift),
            NSMenuItem::separatorItem(mtm),
            std_item("Cut", sel!(cut:), "x", cmd),
            std_item("Copy", sel!(copy:), "c", cmd),
            std_item("Paste", sel!(paste:), "v", cmd),
            std_item("Select All", sel!(selectAll:), "a", cmd),
        ],
    );

    add_submenu(
        "Tab",
        vec![
            action_item("Duplicate Tab", "duplicate", "", NSEventModifierFlags::empty()),
            action_item("Mute / Unmute Tab", "mute", "", NSEventModifierFlags::empty()),
            action_item("Move Tab Left", "moveLeft", "", NSEventModifierFlags::empty()),
            action_item("Move Tab Right", "moveRight", "", NSEventModifierFlags::empty()),
        ],
    );

    add_submenu(
        "View",
        vec![
            action_item("Tab Groups", "sidebar", "", NSEventModifierFlags::empty()),
            action_item("History", "history", "y", cmd),
            action_item("Reload", "reload", "r", cmd),
            action_item("Address", "focus", "l", cmd),
            action_item("Find", "find", "f", cmd),
            action_item("Zoom In", "zoomIn", "=", cmd),
            action_item("Zoom Out", "zoomOut", "-", cmd),
            action_item("Reset Zoom", "zoomReset", "0", cmd),
            action_item("Next Tab", "nextTab", "\t", ctrl),
            action_item("Previous Tab", "previousTab", "\t", ctrl_shift),
            std_item("Toggle Full Screen", sel!(toggleFullScreen:), "f", ctrl_cmd),
        ],
    );

    add_submenu(
        "Privacy",
        vec![
            action_item("Revoke Current Tab Permissions…", "revokePermissions", "", NSEventModifierFlags::empty()),
            action_item("Clear Current Site Data…", "clearSiteData", "", NSEventModifierFlags::empty()),
            action_item("Clear All Browsing Data…", "clearData", "", NSEventModifierFlags::empty()),
        ],
    );

    add_submenu(
        "Tools",
        vec![
            action_item("Agent Workspace…", "agent", "", NSEventModifierFlags::empty()),
            action_item("Stop Agent Now", "stopAgent", "", NSEventModifierFlags::empty()),
            action_item("Start Compatibility Capture", "capture", "", NSEventModifierFlags::empty()),
            action_item("Stop Compatibility Capture", "stopCapture", "", NSEventModifierFlags::empty()),
            action_item("Recover Current Page", "recover", "", NSEventModifierFlags::empty()),
            action_item("Performance Snapshot", "performance", "", NSEventModifierFlags::empty()),
            action_item("Downloads", "downloadList", "J", cmd_shift),
            action_item("Reload Without Cache", "retry", "", NSEventModifierFlags::empty()),
            action_item("Economy Mode", "economy", "", NSEventModifierFlags::empty()),
            action_item("Unload Inactive Tabs", "sleep", "", NSEventModifierFlags::empty()),
            action_item("Open in Default Browser", "external", "", NSEventModifierFlags::empty()),
        ],
    );

    main_menu
}

pub fn run_gui(args: Vec<String>, profile_override: Option<PathBuf>) -> i32 {
    run_with_ready_hook(args, profile_override, NSApplicationActivationPolicy::Regular, None)
}

pub fn run_with_ready_hook(
    args: Vec<String>,
    profile_override: Option<PathBuf>,
    policy: NSApplicationActivationPolicy,
    on_ready_hook: Option<Box<dyn FnOnce(MainThreadMarker, Rc<GensengController>)>>,
) -> i32 {
    let mtm = MainThreadMarker::new().expect("Genseng GUI must run on the main thread");
    let data_dir = user_data_dir(profile_override.as_deref());
    let Some(_lock) = SingleInstanceLock::acquire(&data_dir) else {
        return 0;
    };

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(policy);

    let controller = GensengController::new(mtm, data_dir);
    let menu_actions = Rc::new(RefCell::new(HashMap::new()));
    let delegate = GensengAppDelegate::alloc(mtm).set_ivars(AppDelegateIvars {
        controller,
        menu_actions: Rc::clone(&menu_actions),
        launch_args: args,
        on_ready_hook: RefCell::new(on_ready_hook),
    });
    let delegate: Retained<GensengAppDelegate> = unsafe { msg_send![super(delegate), init] };
    let menu = build_application_menu(mtm, &delegate, &menu_actions);
    app.setMainMenu(Some(&menu));
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    0
}
