use crate::assets::AGENT_HOME_UI_URL;
use crate::dialogs::{choice_dialog, confirm_dialog, save_file_dialog};
use crate::macos::sibling_mcp_binary_path;
use block2::RcBlock;
use genseng_agent_proto::{
    AgentCommand, AgentSocketServer, BridgeDescriptor, SocketHandler, agent_dom_script,
};
use genseng_engine::{
    EngineCallbacks, EngineViewOptions, EngineWebView, MediaKind, NavigationActionInfo,
    NavigationDecision, ResponseActionInfo, SessionKind, WindowFeatureHints, clear_website_data,
    create_data_store, get_store_cookies,
};
use genseng_policy::is_web_url;
use genseng_state::write_json_private;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSDate, NSNotification, NSObject, NSObjectProtocol, NSRunLoop, NSString,
};
use objc2_web_kit::{WKDownload, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct AgentWinIvars {
    on_close: Rc<dyn Fn()>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AgentWinIvars]
    struct AgentWindowDelegate;

    unsafe impl NSObjectProtocol for AgentWindowDelegate {}

    unsafe impl NSWindowDelegate for AgentWindowDelegate {
        #[unsafe(method(windowWillClose:))]
        unsafe fn window_will_close(&self, _notification: &NSNotification) {
            (self.ivars().on_close)();
        }
    }
);

impl AgentWindowDelegate {
    fn new(mtm: MainThreadMarker, on_close: Rc<dyn Fn()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AgentWinIvars { on_close });
        unsafe { msg_send![super(this), init] }
    }
}

struct MainThreadWeakAgent(*const AgentWorkspaceController);

// Safety: `Weak::into_raw` is only dereferenced on the main thread inside `performBlock`
// (or directly on main thread in `Drop`), never from worker threads.
unsafe impl Send for MainThreadWeakAgent {}
unsafe impl Sync for MainThreadWeakAgent {}

impl MainThreadWeakAgent {
    fn from_rc(rc: &Rc<AgentWorkspaceController>) -> Self {
        Self(Weak::into_raw(Rc::downgrade(rc)))
    }

    fn upgrade_on_main(&self, _mtm: MainThreadMarker) -> Option<Rc<AgentWorkspaceController>> {
        let weak = unsafe { Weak::from_raw(self.0) };
        let upgraded = weak.upgrade();
        let _ = Weak::into_raw(weak);
        upgraded
    }
}

impl Drop for MainThreadWeakAgent {
    fn drop(&mut self) {
        let raw = self.0 as usize;
        if MainThreadMarker::new().is_some() {
            unsafe { drop(Weak::from_raw(raw as *const AgentWorkspaceController)) };
        } else {
            let block = RcBlock::new(move || {
                unsafe { drop(Weak::from_raw(raw as *const AgentWorkspaceController)) };
            });
            let main_rl = NSRunLoop::mainRunLoop();
            unsafe { main_rl.performBlock(&block) };
        }
    }
}

struct AgentEngineBridge {
    resolve_asset: Rc<dyn Fn(&str) -> Option<genseng_engine::SchemeAsset>>,
    on_finished_tx: RefCell<Option<mpsc::Sender<Result<(), String>>>>,
    on_stop: Rc<dyn Fn()>,
}

impl EngineCallbacks for AgentEngineBridge {
    fn resolve_scheme_asset(&self, url: &str) -> Option<genseng_engine::SchemeAsset> {
        (self.resolve_asset)(url)
    }

    fn decide_navigation(&self, _view_id: u64, info: NavigationActionInfo) -> NavigationDecision {
        if info.target_url == AGENT_HOME_UI_URL || is_web_url(&info.target_url) {
            NavigationDecision::Allow
        } else {
            NavigationDecision::Cancel
        }
    }

    fn decide_response(&self, _view_id: u64, info: ResponseActionInfo) -> bool {
        !info.can_show_mime_type
    }

    fn create_child_webview(
        &self,
        _parent_view_id: u64,
        _info: NavigationActionInfo,
        _hints: WindowFeatureHints,
        _config: &WKWebViewConfiguration,
    ) -> Option<Retained<WKWebView>> {
        None
    }

    fn on_did_close(&self, _view_id: u64) {}
    fn on_did_start_navigation(&self, _view_id: u64, _url: String) {}
    fn on_did_redirect(&self, _view_id: u64, _url: String) {}
    fn on_did_commit(&self, _view_id: u64, _url: String, _title: String) {}

    fn on_did_finish(
        &self,
        _view_id: u64,
        _url: String,
        _title: String,
        _can_go_back: bool,
        _can_go_forward: bool,
    ) {
        if let Some(tx) = self.on_finished_tx.borrow_mut().take() {
            let _ = tx.send(Ok(()));
        }
    }

    fn on_did_fail(&self, _view_id: u64, _url: String, _code: isize, description: String) {
        if let Some(tx) = self.on_finished_tx.borrow_mut().take() {
            let _ = tx.send(Err(description));
        }
    }

    fn on_process_terminated(&self, _view_id: u64) {
        (self.on_stop)();
    }

    fn on_script_message(
        &self,
        _view_id: u64,
        _channel: String,
        _body: String,
    ) -> Result<String, String> {
        Ok("{}".to_string())
    }

    fn on_media_permission(&self, _view_id: u64, _origin_url: String, _kind: MediaKind) -> bool {
        false
    }

    fn on_open_file_panel(
        &self,
        _view_id: u64,
        _multiple: bool,
        _directories: bool,
    ) -> Vec<PathBuf> {
        Vec::new()
    }

    fn on_js_alert(&self, _view_id: u64, _message: String) {}
    fn on_js_confirm(&self, _view_id: u64, _message: String) -> bool {
        false
    }
    fn on_js_prompt(&self, _view_id: u64, _prompt: String, _default_text: String) -> Option<String> {
        None
    }

    fn on_download_decide_destination(
        &self,
        _download_id: u64,
        _view_id: u64,
        _suggested_filename: String,
        _total_bytes: u64,
        _download: Retained<WKDownload>,
    ) -> Option<PathBuf> {
        None
    }

    fn on_download_finished(
        &self,
        _download_id: u64,
        _error: Option<String>,
        _resume_data: Option<Vec<u8>>,
    ) {
    }
}

struct ActiveAgentSession {
    _epoch: u64,
    window: Retained<NSWindow>,
    _win_delegate: Retained<AgentWindowDelegate>,
    webview: EngineWebView,
    bridge_callbacks: Rc<AgentEngineBridge>,
    data_store: Retained<WKWebsiteDataStore>,
    server: AgentSocketServer,
    descriptor_path: PathBuf,
}

pub struct AgentWorkspaceController {
    user_data_dir: PathBuf,
    epoch: Cell<u64>,
    starting: Cell<bool>,
    active: RefCell<Option<ActiveAgentSession>>,
    notify_ui: Rc<dyn Fn()>,
}

impl AgentWorkspaceController {
    pub fn new(user_data_dir: PathBuf, notify_ui: Rc<dyn Fn()>) -> Self {
        Self {
            user_data_dir,
            epoch: Cell::new(0),
            starting: Cell::new(false),
            active: RefCell::new(None),
            notify_ui,
        }
    }

    pub fn enabled(&self) -> bool {
        self.active.borrow().is_some()
    }

    pub fn socket_path(&self) -> Option<PathBuf> {
        self.active
            .borrow()
            .as_ref()
            .map(|s| s.server.socket_path.clone())
    }

    pub fn current_url(&self) -> String {
        self.active
            .borrow()
            .as_ref()
            .map(|s| s.webview.current_url())
            .unwrap_or_default()
    }

    pub fn eval_page_js_sync(&self, script: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        {
            let guard = self.active.borrow();
            let sess = guard.as_ref().ok_or("Agent stopped")?;
            sess.webview.eval_page_js(script, move |res| {
                let _ = tx.send(res);
            });
        }
        pump_until(&rx, Duration::from_secs(10))?
    }

    pub fn get_cookies_sync(&self) -> Vec<(String, String, String)> {
        let (tx, rx) = mpsc::channel();
        {
            let guard = self.active.borrow();
            let Some(sess) = guard.as_ref() else {
                return Vec::new();
            };
            get_store_cookies(&sess.data_store, move |cookies| {
                let _ = tx.send(cookies);
            });
        }
        pump_until(&rx, Duration::from_secs(5)).unwrap_or_default()
    }

    pub fn show_panel(self: &Rc<Self>, mtm: MainThreadMarker) {
        if self.starting.get() {
            return;
        }
        if self.enabled() {
            let choice = choice_dialog(
                mtm,
                "Agent Workspace is enabled",
                "Only the separate agent window is exposed. Stop disconnects agents and closes that window; submitted actions cannot be undone.",
                &["Cancel", "Show Workspace", "Export MCP Configuration", "Stop Agent"],
            );
            match choice {
                1 => {
                    let win_opt = self.active.borrow().as_ref().map(|s| s.window.clone());
                    if let Some(win) = win_opt {
                        win.makeKeyAndOrderFront(None);
                    }
                }
                2 => self.export_config(mtm),
                3 => self.stop(mtm),
                _ => {}
            }
            return;
        }

        self.starting.set(true);
        let allowed = confirm_dialog(
            mtm,
            "Enable experimental Agent Workspace?",
            "A local MCP client can read page text in a separate, temporary browser session. Personal tabs and cookies are not shared. Each navigation, click, fill or scroll asks for approval. Only enable for a trusted local agent. Downloads, popups, media and site permissions are blocked in this version. Close the workspace or use Stop Agent to revoke access.",
            "Enable",
            "Cancel",
            false,
        );
        if !allowed {
            self.starting.set(false);
            return;
        }

        let next_epoch = self.epoch.get() + 1;
        self.epoch.set(next_epoch);

        let data_store = create_data_store(mtm, SessionKind::AgentEphemeral);
        let self_for_stop = Rc::clone(self);
        let bridge_callbacks = Rc::new(AgentEngineBridge {
            resolve_asset: Rc::new(crate::assets::resolve_ui_asset),
            on_finished_tx: RefCell::new(None),
            on_stop: Rc::new(move || {
                if let Some(mtm_now) = MainThreadMarker::new() {
                    self_for_stop.stop(mtm_now);
                }
            }),
        });

        let webview = EngineWebView::new(
            mtm,
            900_000 + next_epoch,
            SessionKind::AgentEphemeral,
            &data_store,
            Rc::clone(&bridge_callbacks) as Rc<dyn EngineCallbacks>,
            EngineViewOptions {
                register_ui_scheme: true,
                register_chrome_bridge: false,
                install_meta_hooks: false,
            },
        );

        let rect = CGRect::new(CGPoint::new(120.0, 120.0), CGSize::new(1040.0, 760.0));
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
        window.setTitle(&NSString::from_str("Genseng Agent — close this window to stop"));
        unsafe { window.setReleasedWhenClosed(false) };

        let self_for_close = Rc::clone(self);
        let win_delegate = AgentWindowDelegate::new(
            mtm,
            Rc::new(move || {
                if self_for_close.epoch.get() == next_epoch
                    && let Some(mtm_now) = MainThreadMarker::new()
                {
                    self_for_close.stop(mtm_now);
                }
            }),
        );
        window.setDelegate(Some(ProtocolObject::from_ref(&*win_delegate)));

        if let Some(content) = window.contentView() {
            let bounds = content.bounds();
            webview.set_frame(0.0, 0.0, bounds.size.width, bounds.size.height);
            webview.webview.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content.addSubview(&webview.webview);
        }
        webview.load_url(AGENT_HOME_UI_URL);
        window.makeKeyAndOrderFront(None);

        let weak_agent = Arc::new(MainThreadWeakAgent::from_rc(self));
        let handler: SocketHandler = Arc::new(move |cmd, cancelled| {
            let (reply_tx, reply_rx) = mpsc::channel();
            let weak_for_block = Arc::clone(&weak_agent);
            let block = RcBlock::new(move || {
                let Some(mtm_main) = MainThreadMarker::new() else {
                    let _ = reply_tx.send(Err("Main thread unavailable".to_string()));
                    return;
                };
                let Some(ctrl) = weak_for_block.upgrade_on_main(mtm_main) else {
                    let _ = reply_tx.send(Err("Agent stopped".to_string()));
                    return;
                };
                let res = ctrl.execute_command_on_main(mtm_main, next_epoch, cmd.clone(), &cancelled);
                let _ = reply_tx.send(res);
            });
            let main_rl = NSRunLoop::mainRunLoop();
            unsafe { main_rl.performBlock(&block) };
            reply_rx
                .recv_timeout(Duration::from_secs(85))
                .unwrap_or_else(|_| Err("Agent timed out".to_string()))
        });

        match AgentSocketServer::start(handler) {
            Ok(server) => {
                let descriptor_path = self.user_data_dir.join("agent-bridge.json");
                let _ = write_json_private(
                    &descriptor_path,
                    &BridgeDescriptor {
                        socket_path: server.socket_path.to_string_lossy().into_owned(),
                    },
                );
                *self.active.borrow_mut() = Some(ActiveAgentSession {
                    _epoch: next_epoch,
                    window,
                    _win_delegate: win_delegate,
                    webview,
                    bridge_callbacks,
                    data_store,
                    server,
                    descriptor_path,
                });
                self.starting.set(false);
                (self.notify_ui)();
                self.export_config(mtm);
            }
            Err(_) => {
                self.starting.set(false);
                self.stop(mtm);
            }
        }
    }

    fn execute_command_on_main(
        &self,
        mtm: MainThreadMarker,
        expected_epoch: u64,
        cmd: AgentCommand,
        cancelled: &AtomicBool,
    ) -> Result<Value, String> {
        let valid = || {
            self.epoch.get() == expected_epoch
                && self.active.borrow().is_some()
                && !cancelled.load(Ordering::SeqCst)
        };
        if !valid() {
            return Err("Agent stopped".to_string());
        }

        let initial_url = {
            let guard = self.active.borrow();
            let sess = guard.as_ref().ok_or("Agent stopped")?;
            sess.webview.current_url()
        };

        if !matches!(cmd, AgentCommand::Snapshot) {
            let mut detail = String::new();
            match &cmd {
                AgentCommand::Navigate { url } => {
                    detail = url.clone();
                }
                AgentCommand::Scroll { pixels } => {
                    detail = format!("Scroll: {pixels} pixels");
                }
                AgentCommand::Click { r#ref } | AgentCommand::Fill { r#ref, .. } => {
                    let desc_val = self.eval_agent_sync(
                        mtm,
                        &agent_dom_script("describe", &json!({ "ref": r#ref })),
                    )?;
                    let label = desc_val
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("control");
                    if let AgentCommand::Fill { text, .. } = &cmd {
                        detail = format!("Field: {label}\nText to send: {text}");
                    } else {
                        detail = format!("Control: {label}");
                    }
                }
                AgentCommand::Snapshot => {}
            }
            let action_name = match &cmd {
                AgentCommand::Navigate { .. } => "navigate",
                AgentCommand::Click { .. } => "click",
                AgentCommand::Fill { .. } => "fill",
                AgentCommand::Scroll { .. } => "scroll",
                AgentCommand::Snapshot => "snapshot",
            };
            let approved = confirm_dialog(
                mtm,
                &format!("Allow agent action: {action_name}?"),
                &format!(
                    "Page: {initial_url}\n\n{detail}\n\nThis action may submit data or change the website. Check the page before approving."
                ),
                "Allow Once",
                "Deny",
                false,
            );
            let current_url = self
                .active
                .borrow()
                .as_ref()
                .map(|s| s.webview.current_url())
                .unwrap_or_default();
            if !approved || !valid() || current_url != initial_url {
                return Err("Denied or page changed".to_string());
            }
        }

        match cmd {
            AgentCommand::Navigate { url } => {
                let (tx, rx) = mpsc::channel();
                {
                    let guard = self.active.borrow();
                    let sess = guard.as_ref().ok_or("Agent stopped")?;
                    *sess.bridge_callbacks.on_finished_tx.borrow_mut() = Some(tx);
                    sess.webview.load_url(&url);
                }
                pump_until(&rx, Duration::from_secs(20))??;
                if !valid() {
                    return Err("Agent stopped".to_string());
                }
                let final_url = self
                    .active
                    .borrow()
                    .as_ref()
                    .map(|s| s.webview.current_url())
                    .unwrap_or_default();
                Ok(json!({ "url": final_url }))
            }
            AgentCommand::Snapshot => {
                self.eval_agent_sync(mtm, &agent_dom_script("genseng_snapshot", &json!({})))
            }
            AgentCommand::Click { r#ref } => {
                self.eval_agent_sync(mtm, &agent_dom_script("genseng_click", &json!({ "ref": r#ref })))
            }
            AgentCommand::Fill { r#ref, text } => self.eval_agent_sync(
                mtm,
                &agent_dom_script("genseng_fill", &json!({ "ref": r#ref, "text": text })),
            ),
            AgentCommand::Scroll { pixels } => self.eval_agent_sync(
                mtm,
                &agent_dom_script("genseng_scroll", &json!({ "pixels": pixels })),
            ),
        }
    }

    fn eval_agent_sync(&self, _mtm: MainThreadMarker, script: &str) -> Result<Value, String> {
        let (tx, rx) = mpsc::channel();
        {
            let guard = self.active.borrow();
            let sess = guard.as_ref().ok_or("Agent stopped")?;
            sess.webview.eval_agent_js(script, move |res| {
                let _ = tx.send(res);
            });
        }
        let raw = pump_until(&rx, Duration::from_secs(10))??;
        serde_json::from_str(&raw).map_err(|e| format!("Invalid DOM response: {e}"))
    }

    pub fn export_config(&self, mtm: MainThreadMarker) {
        let descriptor = {
            let guard = self.active.borrow();
            let Some(sess) = guard.as_ref() else {
                return;
            };
            sess.descriptor_path.clone()
        };
        let Some(output_path) = save_file_dialog(mtm, "Genseng-MCP.json") else {
            return;
        };
        if !self.enabled() {
            return;
        }
        let mcp_bin = sibling_mcp_binary_path();
        let config = json!({
            "mcpServers": {
                "genseng": {
                    "command": mcp_bin,
                    "args": [descriptor.to_string_lossy()]
                }
            }
        });
        let _ = write_json_private(&output_path, &config);
    }

    pub fn stop(&self, mtm: MainThreadMarker) {
        self.epoch.set(self.epoch.get() + 1);
        let sess_opt = self.active.borrow_mut().take();
        if let Some(mut sess) = sess_opt {
            sess.server.stop();
            let _ = fs::remove_file(&sess.descriptor_path);
            sess.webview.close_and_detach();
            sess.window.setDelegate(None);
            sess.window.close();
            clear_website_data(mtm, &sess.data_store, None, || {});
        }
        (self.notify_ui)();
    }
}

pub fn pump_until<T>(rx: &mpsc::Receiver<T>, timeout: Duration) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    let rl = NSRunLoop::currentRunLoop();
    while Instant::now() < deadline {
        if let Ok(val) = rx.try_recv() {
            return Ok(val);
        }
        let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
        rl.runUntilDate(&until);
    }
    Err("Operation timed out".to_string())
}
