#![allow(non_snake_case)]

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSModalResponse, NSOpenPanel, NSPrintInfo, NSPrintOperation, NSWindow,
};
use objc2_core_foundation::{CGFloat, CGRect};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSHTTPCookie, NSHTTPURLResponse, NSNumber, NSObject,
    NSObjectProtocol, NSProgress, NSString, NSURL, NSURLRequest, NSURLResponse,
};
use objc2_web_kit::{
    WKContentWorld, WKDownload, WKDownloadDelegate, WKFindConfiguration, WKFindResult, WKFrameInfo,
    WKMediaCaptureState, WKMediaCaptureType, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKOpenPanelParameters, WKPDFConfiguration, WKPermissionDecision,
    WKScriptMessage, WKScriptMessageHandlerWithReply, WKSecurityOrigin, WKUIDelegate,
    WKURLSchemeHandler, WKURLSchemeTask, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWebpagePreferences,
    WKWebsiteDataRecord, WKWebsiteDataStore, WKWindowFeatures,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    PersistentDefault,
    PrivateEphemeral,
    IsolatedNoJs,
    AgentEphemeral,
}

#[derive(Debug, Clone)]
pub struct SchemeAsset {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct NavigationActionInfo {
    pub target_url: String,
    pub source_url: String,
    pub is_main_frame: bool,
    pub is_new_window: bool,
    pub is_background: bool,
    pub is_download_attr: bool,
    pub features: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDecision {
    Allow,
    Cancel,
    Download,
}

#[derive(Debug, Clone)]
pub struct ResponseActionInfo {
    pub url: String,
    pub mime_type: String,
    pub can_show_mime_type: bool,
    pub is_main_frame: bool,
    pub status_code: Option<u16>,
    pub grpc_status: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Camera,
    Microphone,
    CameraAndMicrophone,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowFeatureHints {
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

pub trait EngineCallbacks {
    fn resolve_scheme_asset(&self, url: &str) -> Option<SchemeAsset>;
    fn decide_navigation(&self, view_id: u64, info: NavigationActionInfo) -> NavigationDecision;
    fn decide_response(&self, view_id: u64, info: ResponseActionInfo) -> bool;
    fn create_child_webview(
        &self,
        parent_view_id: u64,
        info: NavigationActionInfo,
        hints: WindowFeatureHints,
        config: &WKWebViewConfiguration,
    ) -> Option<Retained<WKWebView>>;
    fn on_did_close(&self, view_id: u64);
    fn on_did_start_navigation(&self, view_id: u64, url: String);
    fn on_did_redirect(&self, view_id: u64, url: String);
    fn on_did_commit(&self, view_id: u64, url: String, title: String);
    fn on_did_finish(
        &self,
        view_id: u64,
        url: String,
        title: String,
        can_go_back: bool,
        can_go_forward: bool,
    );
    fn on_did_fail(&self, view_id: u64, url: String, code: isize, description: String);
    fn on_process_terminated(&self, view_id: u64);
    fn on_script_message(
        &self,
        view_id: u64,
        channel: String,
        body: String,
    ) -> Result<String, String>;
    fn on_media_permission(&self, view_id: u64, origin_url: String, kind: MediaKind) -> bool;
    fn on_open_file_panel(
        &self,
        view_id: u64,
        multiple: bool,
        directories: bool,
    ) -> Vec<PathBuf>;
    fn on_js_alert(&self, view_id: u64, message: String);
    fn on_js_confirm(&self, view_id: u64, message: String) -> bool;
    fn on_js_prompt(&self, view_id: u64, prompt: String, default_text: String) -> Option<String>;
    fn on_download_decide_destination(
        &self,
        download_id: u64,
        view_id: u64,
        suggested_filename: String,
        total_bytes: u64,
        download: Retained<WKDownload>,
    ) -> Option<PathBuf>;
    fn on_download_finished(
        &self,
        download_id: u64,
        error: Option<String>,
        resume_data: Option<Vec<u8>>,
    );
}

#[derive(Clone)]
pub struct HandlerIvars {
    view_id: u64,
    callbacks: Rc<dyn EngineCallbacks>,
    is_no_js: bool,
    download_ids: Rc<RefCell<HashMap<usize, u64>>>,
    stopped_tasks: Rc<RefCell<Vec<usize>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    pub struct GensengWebViewDelegate;

    unsafe impl NSObjectProtocol for GensengWebViewDelegate {}

    unsafe impl WKURLSchemeHandler for GensengWebViewDelegate {
        #[unsafe(method(webView:startURLSchemeTask:))]
        unsafe fn webView_startURLSchemeTask(
            &self,
            _web_view: &WKWebView,
            url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
        ) {
            let task_ptr = url_scheme_task as *const ProtocolObject<dyn WKURLSchemeTask> as usize;
            let request = unsafe { url_scheme_task.request() };
            let url_str = request
                .URL()
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();

            let ivars = self.ivars();
            if ivars.stopped_tasks.borrow().contains(&task_ptr) {
                return;
            }

            if let Some(asset) = ivars.callbacks.resolve_scheme_asset(&url_str) {
                if let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(&url_str)) {
                    let keys = [
                        NSString::from_str("Content-Type"),
                        NSString::from_str("Cache-Control"),
                    ];
                    let vals = [
                        NSString::from_str(&asset.mime_type),
                        NSString::from_str("no-store"),
                    ];
                    let key_refs = [&*keys[0], &*keys[1]];
                    let val_refs = [&*vals[0], &*vals[1]];
                    let headers = NSDictionary::from_slices(&key_refs, &val_refs);
                    let http_ver = NSString::from_str("HTTP/1.1");
                    if let Some(resp) = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                        NSHTTPURLResponse::alloc(),
                        &ns_url,
                        200,
                        Some(&http_ver),
                        Some(&headers),
                    ) {
                        let data = NSData::with_bytes(&asset.bytes);
                        unsafe {
                            let base_resp: &NSURLResponse =
                                &*(Retained::as_ptr(&resp) as *const NSURLResponse);
                            url_scheme_task.didReceiveResponse(base_resp);
                            url_scheme_task.didReceiveData(&data);
                            url_scheme_task.didFinish();
                        }
                        return;
                    }
                }
            }

            let domain = NSString::from_str("GensengSchemeError");
            let err = unsafe { NSError::errorWithDomain_code_userInfo(&domain, 404, None) };
            unsafe { url_scheme_task.didFailWithError(&err) };
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        unsafe fn webView_stopURLSchemeTask(
            &self,
            _web_view: &WKWebView,
            url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
        ) {
            let task_ptr = url_scheme_task as *const ProtocolObject<dyn WKURLSchemeTask> as usize;
            self.ivars().stopped_tasks.borrow_mut().push(task_ptr);
        }
    }

    unsafe impl WKScriptMessageHandlerWithReply for GensengWebViewDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:replyHandler:))]
        unsafe fn userContentController_didReceiveScriptMessage_replyHandler(
            &self,
            _user_content_controller: &WKUserContentController,
            message: &WKScriptMessage,
            reply_handler: &block2::DynBlock<dyn Fn(*mut AnyObject, *mut NSString)>,
        ) {
            let channel = unsafe { message.name() }.to_string();
            let body_obj = unsafe { message.body() };
            let body_str = if let Ok(ns) = body_obj.downcast::<NSString>() {
                ns.to_string()
            } else {
                "{}".to_string()
            };
            let ivars = self.ivars();
            match ivars.callbacks.on_script_message(ivars.view_id, channel, body_str) {
                Ok(reply_json) => {
                    let ns = NSString::from_str(&reply_json);
                    let ptr = Retained::as_ptr(&ns) as *mut AnyObject;
                    reply_handler.call((ptr, std::ptr::null_mut()));
                }
                Err(err_msg) => {
                    let ns_err = NSString::from_str(&err_msg);
                    let ptr = Retained::as_ptr(&ns_err) as *mut NSString;
                    reply_handler.call((std::ptr::null_mut(), ptr));
                }
            }
        }
    }

    unsafe impl WKNavigationDelegate for GensengWebViewDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:preferences:decisionHandler:))]
        unsafe fn webView_decidePolicyForNavigationAction_preferences_decisionHandler(
            &self,
            web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            preferences: &WKWebpagePreferences,
            decision_handler: &block2::DynBlock<
                dyn Fn(WKNavigationActionPolicy, NonNull<WKWebpagePreferences>),
            >,
        ) {
            let ivars = self.ivars();
            if ivars.is_no_js {
                unsafe { preferences.setAllowsContentJavaScript(false) };
            }
            let target_url = unsafe { navigation_action.request().URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let source_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let is_main_frame = unsafe { navigation_action.targetFrame() }
                .is_some_and(|f| unsafe { f.isMainFrame() });
            let is_new_window = unsafe { navigation_action.targetFrame() }.is_none();
            let is_download_attr = unsafe { navigation_action.shouldPerformDownload() };
            let modifiers = unsafe { navigation_action.modifierFlags() };
            let button = unsafe { navigation_action.buttonNumber() };
            let is_background = modifiers.contains(objc2_app_kit::NSEventModifierFlags::Command)
                || button == 2;

            let info = NavigationActionInfo {
                target_url,
                source_url,
                is_main_frame,
                is_new_window,
                is_background,
                is_download_attr,
                features: String::new(),
            };
            let policy = match ivars.callbacks.decide_navigation(ivars.view_id, info) {
                NavigationDecision::Allow => WKNavigationActionPolicy::Allow,
                NavigationDecision::Cancel => WKNavigationActionPolicy::Cancel,
                NavigationDecision::Download => WKNavigationActionPolicy::Download,
            };
            let prefs_ptr = NonNull::from(preferences);
            decision_handler.call((policy, prefs_ptr));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        unsafe fn webView_decidePolicyForNavigationResponse_decisionHandler(
            &self,
            _web_view: &WKWebView,
            navigation_response: &WKNavigationResponse,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let ivars = self.ivars();
            let resp = unsafe { navigation_response.response() };
            let url = resp
                .URL()
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let mime_type = resp
                .MIMEType()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let can_show = unsafe { navigation_response.canShowMIMEType() };
            let is_main_frame = unsafe { navigation_response.isForMainFrame() };

            let (status_code, grpc_status) = if let Some(http_resp) =
                resp.downcast_ref::<NSHTTPURLResponse>()
            {
                let code = u16::try_from(http_resp.statusCode()).ok();
                let grpc_key = NSString::from_str("grpc-status");
                let grpc = http_resp
                    .valueForHTTPHeaderField(&grpc_key)
                    .and_then(|s| s.to_string().trim().parse::<u8>().ok())
                    .filter(|g| *g <= 16);
                (code, grpc)
            } else {
                (None, None)
            };

            let as_download = ivars.callbacks.decide_response(
                ivars.view_id,
                ResponseActionInfo {
                    url,
                    mime_type,
                    can_show_mime_type: can_show,
                    is_main_frame,
                    status_code,
                    grpc_status,
                },
            );
            let policy = if as_download {
                WKNavigationResponsePolicy::Download
            } else {
                WKNavigationResponsePolicy::Allow
            };
            decision_handler.call((policy,));
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        unsafe fn webView_didStartProvisionalNavigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            ivars.callbacks.on_did_start_navigation(ivars.view_id, url);
        }

        #[unsafe(method(webView:didReceiveServerRedirectForProvisionalNavigation:))]
        unsafe fn webView_didReceiveServerRedirectForProvisionalNavigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            ivars.callbacks.on_did_redirect(ivars.view_id, url);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        unsafe fn webView_didCommitNavigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let title = unsafe { web_view.title() }
                .map(|s| s.to_string())
                .unwrap_or_default();
            ivars.callbacks.on_did_commit(ivars.view_id, url, title);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        unsafe fn webView_didFinishNavigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let title = unsafe { web_view.title() }
                .map(|s| s.to_string())
                .unwrap_or_default();
            let back = unsafe { web_view.canGoBack() };
            let forward = unsafe { web_view.canGoForward() };
            ivars
                .callbacks
                .on_did_finish(ivars.view_id, url, title, back, forward);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn webView_didFailProvisionalNavigation_withError(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            ivars.callbacks.on_did_fail(
                ivars.view_id,
                url,
                error.code(),
                error.localizedDescription().to_string(),
            );
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn webView_didFailNavigation_withError(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            let ivars = self.ivars();
            let url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            ivars.callbacks.on_did_fail(
                ivars.view_id,
                url,
                error.code(),
                error.localizedDescription().to_string(),
            );
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        unsafe fn webViewWebContentProcessDidTerminate(&self, _web_view: &WKWebView) {
            let ivars = self.ivars();
            ivars.callbacks.on_process_terminated(ivars.view_id);
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        unsafe fn webView_navigationAction_didBecomeDownload(
            &self,
            _web_view: &WKWebView,
            _navigation_action: &WKNavigationAction,
            download: &WKDownload,
        ) {
            unsafe { download.setDelegate(Some(ProtocolObject::from_ref(self))) };
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        unsafe fn webView_navigationResponse_didBecomeDownload(
            &self,
            _web_view: &WKWebView,
            _navigation_response: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            unsafe { download.setDelegate(Some(ProtocolObject::from_ref(self))) };
        }
    }

    unsafe impl WKDownloadDelegate for GensengWebViewDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        unsafe fn download_decideDestinationUsingResponse_suggestedFilename_completionHandler(
            &self,
            download: &WKDownload,
            response: &NSURLResponse,
            suggested_filename: &NSString,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let ivars = self.ivars();
            let dl_ptr = download as *const WKDownload as usize;
            let existing = ivars.download_ids.borrow().get(&dl_ptr).copied();
            let download_id = existing.unwrap_or_else(|| {
                let id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::SeqCst);
                ivars.download_ids.borrow_mut().insert(dl_ptr, id);
                id
            });
            let total_bytes = u64::try_from(response.expectedContentLength()).unwrap_or(0);
            let retained_dl = download.retain();
            let dest = ivars.callbacks.on_download_decide_destination(
                download_id,
                ivars.view_id,
                suggested_filename.to_string(),
                total_bytes,
                retained_dl,
            );
            if let Some(path) = dest {
                let ns_path = NSString::from_str(&path.to_string_lossy());
                let ns_url = NSURL::fileURLWithPath(&ns_path);
                completion_handler.call((Retained::as_ptr(&ns_url) as *mut NSURL,));
            } else {
                completion_handler.call((std::ptr::null_mut(),));
            }
        }

        #[unsafe(method(downloadDidFinish:))]
        unsafe fn downloadDidFinish(&self, download: &WKDownload) {
            let ivars = self.ivars();
            let dl_ptr = download as *const WKDownload as usize;
            if let Some(download_id) = ivars.download_ids.borrow_mut().remove(&dl_ptr) {
                ivars.callbacks.on_download_finished(download_id, None, None);
            }
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        unsafe fn download_didFailWithError_resumeData(
            &self,
            download: &WKDownload,
            error: &NSError,
            resume_data: Option<&NSData>,
        ) {
            let ivars = self.ivars();
            let dl_ptr = download as *const WKDownload as usize;
            if let Some(download_id) = ivars.download_ids.borrow_mut().remove(&dl_ptr) {
                ivars.callbacks.on_download_finished(
                    download_id,
                    Some(error.localizedDescription().to_string()),
                    resume_data.map(|d| d.to_vec()),
                );
            }
        }
    }

    unsafe impl WKUIDelegate for GensengWebViewDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        unsafe fn webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
            &self,
            web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            window_features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            let ivars = self.ivars();
            let target_url = unsafe { navigation_action.request().URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let source_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString().map(|s| s.to_string()))
                .unwrap_or_default();
            let modifiers = unsafe { navigation_action.modifierFlags() };
            let button = unsafe { navigation_action.buttonNumber() };
            let is_background = modifiers.contains(objc2_app_kit::NSEventModifierFlags::Command)
                || button == 2;
            let hints = WindowFeatureHints {
                width: unsafe { window_features.width() }.map(|n| n.as_f64()),
                height: unsafe { window_features.height() }.map(|n| n.as_f64()),
                x: unsafe { window_features.x() }.map(|n| n.as_f64()),
                y: unsafe { window_features.y() }.map(|n| n.as_f64()),
            };
            let mut feature_parts = Vec::new();
            if hints.width.is_some() {
                feature_parts.push("width=1");
            }
            if hints.height.is_some() {
                feature_parts.push("height=1");
            }
            let info = NavigationActionInfo {
                target_url,
                source_url,
                is_main_frame: true,
                is_new_window: true,
                is_background,
                is_download_attr: unsafe { navigation_action.shouldPerformDownload() },
                features: feature_parts.join(","),
            };
            ivars
                .callbacks
                .create_child_webview(ivars.view_id, info, hints, configuration)
        }

        #[unsafe(method(webViewDidClose:))]
        unsafe fn webViewDidClose(&self, _web_view: &WKWebView) {
            let ivars = self.ivars();
            ivars.callbacks.on_did_close(ivars.view_id);
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        unsafe fn webView_requestMediaCapturePermissionForOrigin_initiatedByFrame_type_decisionHandler(
            &self,
            _web_view: &WKWebView,
            origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            capture_type: WKMediaCaptureType,
            decision_handler: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            let ivars = self.ivars();
            let proto = unsafe { origin.protocol() }.to_string();
            let host = unsafe { origin.host() }.to_string();
            let port = unsafe { origin.port() };
            let origin_url = if port > 0 {
                format!("{proto}://{host}:{port}")
            } else {
                format!("{proto}://{host}")
            };
            let kind = match capture_type {
                WKMediaCaptureType::Camera => MediaKind::Camera,
                WKMediaCaptureType::Microphone => MediaKind::Microphone,
                _ => MediaKind::CameraAndMicrophone,
            };
            let allowed = ivars
                .callbacks
                .on_media_permission(ivars.view_id, origin_url, kind);
            let decision = if allowed {
                WKPermissionDecision::Grant
            } else {
                WKPermissionDecision::Deny
            };
            decision_handler.call((decision,));
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        unsafe fn webView_runOpenPanelWithParameters_initiatedByFrame_completionHandler(
            &self,
            _web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let ivars = self.ivars();
            let multiple = unsafe { parameters.allowsMultipleSelection() };
            let directories = unsafe { parameters.allowsDirectories() };
            let paths = ivars
                .callbacks
                .on_open_file_panel(ivars.view_id, multiple, directories);
            if paths.is_empty() {
                completion_handler.call((std::ptr::null_mut(),));
            } else {
                let urls: Vec<Retained<NSURL>> = paths
                    .iter()
                    .map(|p| NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())))
                    .collect();
                let arr = NSArray::from_retained_slice(&urls);
                completion_handler.call((Retained::as_ptr(&arr) as *mut NSArray<NSURL>,));
            }
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        unsafe fn webView_runJavaScriptAlertPanelWithMessage_initiatedByFrame_completionHandler(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            _frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let ivars = self.ivars();
            ivars
                .callbacks
                .on_js_alert(ivars.view_id, message.to_string());
            completion_handler.call(());
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        unsafe fn webView_runJavaScriptConfirmPanelWithMessage_initiatedByFrame_completionHandler(
            &self,
            _web_view: &WKWebView,
            message: &NSString,
            _frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn(Bool)>,
        ) {
            let ivars = self.ivars();
            let ok = ivars
                .callbacks
                .on_js_confirm(ivars.view_id, message.to_string());
            completion_handler.call((Bool::new(ok),));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        unsafe fn webView_runJavaScriptTextInputPanelWithPrompt_defaultText_initiatedByFrame_completionHandler(
            &self,
            _web_view: &WKWebView,
            prompt: &NSString,
            default_text: Option<&NSString>,
            _frame: &WKFrameInfo,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let ivars = self.ivars();
            let def = default_text.map(|s| s.to_string()).unwrap_or_default();
            if let Some(val) = ivars
                .callbacks
                .on_js_prompt(ivars.view_id, prompt.to_string(), def)
            {
                let ns = NSString::from_str(&val);
                completion_handler.call((Retained::as_ptr(&ns) as *mut NSString,));
            } else {
                completion_handler.call((std::ptr::null_mut(),));
            }
        }
    }
);

impl GensengWebViewDelegate {
    fn new(
        mtm: MainThreadMarker,
        view_id: u64,
        callbacks: Rc<dyn EngineCallbacks>,
        is_no_js: bool,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars {
            view_id,
            callbacks,
            is_no_js,
            download_ids: Rc::new(RefCell::new(HashMap::new())),
            stopped_tasks: Rc::new(RefCell::new(Vec::new())),
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub fn default_open_panel(
    mtm: MainThreadMarker,
    multiple: bool,
    directories: bool,
) -> Vec<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setAllowsMultipleSelection(multiple);
    panel.setCanChooseDirectories(directories);
    panel.setCanChooseFiles(!directories);
    if panel.runModal() == 1 {
        let urls = panel.URLs();
        (0..urls.len())
            .filter_map(|i| urls.objectAtIndex(i).path().map(|p| PathBuf::from(p.to_string())))
            .collect()
    } else {
        Vec::new()
    }
}

pub fn show_alert_sync(
    _mtm: MainThreadMarker,
    title: &str,
    detail: &str,
    buttons: &[&str],
    warning: bool,
    parent: Option<&NSWindow>,
) -> usize {
    let alert = NSAlert::new(MainThreadMarker::new().expect("main thread"));
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.setAlertStyle(if warning {
        NSAlertStyle::Warning
    } else {
        NSAlertStyle::Informational
    });
    for label in buttons {
        alert.addButtonWithTitle(&NSString::from_str(label));
    }
    let _ = parent;
    let resp: NSModalResponse = alert.runModal();
    // NSAlertFirstButtonReturn = 1000
    usize::try_from(resp - 1000).unwrap_or(0)
}

const META_SCRIPT: &str = r#"
(function(){
  if (window.__gensengMetaInstalled) return;
  window.__gensengMetaInstalled = true;
  function sendFavicons() {
    try {
      const icons = [...document.querySelectorAll('link[rel~="icon"],link[rel="shortcut icon"],link[rel="apple-touch-icon"]')]
        .map(el => el.href).filter(Boolean);
      if (icons.length) {
        window.webkit?.messageHandlers?.gensengMeta?.postMessage(JSON.stringify({ type: 'favicons', icons, url: location.href }));
      }
    } catch {}
  }
  let editedSent = false;
  function markEdited() {
    if (editedSent) return;
    editedSent = true;
    try {
      window.webkit?.messageHandlers?.gensengMeta?.postMessage(JSON.stringify({ type: 'edited' }));
    } catch {}
  }
  document.addEventListener('input', markEdited, true);
  window.addEventListener('DOMContentLoaded', sendFavicons, { once: true });
  setTimeout(sendFavicons, 250);
  const obs = new MutationObserver(sendFavicons);
  if (document.head) obs.observe(document.head, { childList: true, subtree: true, attributes: true });
})();
"#;

pub struct EngineWebView {
    pub view_id: u64,
    pub webview: Retained<WKWebView>,
    delegate: Retained<GensengWebViewDelegate>,
    agent_world: Retained<WKContentWorld>,
    meta_world: Retained<WKContentWorld>,
    muted: Cell<bool>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EngineViewOptions {
    pub register_ui_scheme: bool,
    pub register_chrome_bridge: bool,
    pub install_meta_hooks: bool,
}

impl EngineWebView {
    pub fn new(
        mtm: MainThreadMarker,
        view_id: u64,
        session_kind: SessionKind,
        data_store: &WKWebsiteDataStore,
        callbacks: Rc<dyn EngineCallbacks>,
        opts: EngineViewOptions,
    ) -> Self {
        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe { config.setWebsiteDataStore(data_store) };
        let prefs = unsafe { config.preferences() };
        unsafe {
            prefs.setJavaScriptCanOpenWindowsAutomatically(true);
        }
        let is_no_js = session_kind == SessionKind::IsolatedNoJs;
        if is_no_js {
            let def_prefs = unsafe { config.defaultWebpagePreferences() };
            unsafe { def_prefs.setAllowsContentJavaScript(false) };
        }

        let delegate = GensengWebViewDelegate::new(mtm, view_id, callbacks, is_no_js);
        let agent_world =
            unsafe { WKContentWorld::worldWithName(&NSString::from_str("genseng-agent"), mtm) };
        let meta_world =
            unsafe { WKContentWorld::worldWithName(&NSString::from_str("genseng-meta"), mtm) };

        let ucc = unsafe { config.userContentController() };
        if opts.register_ui_scheme {
            unsafe {
                config.setURLSchemeHandler_forURLScheme(
                    Some(ProtocolObject::from_ref(&*delegate)),
                    &NSString::from_str("genseng-ui"),
                );
            }
        }
        if opts.register_chrome_bridge {
            unsafe {
                let page_world = WKContentWorld::pageWorld(mtm);
                ucc.addScriptMessageHandlerWithReply_contentWorld_name(
                    ProtocolObject::from_ref(&*delegate),
                    &page_world,
                    &NSString::from_str("genseng"),
                );
            }
        }
        if opts.install_meta_hooks {
            unsafe {
                ucc.addScriptMessageHandlerWithReply_contentWorld_name(
                    ProtocolObject::from_ref(&*delegate),
                    &meta_world,
                    &NSString::from_str("gensengMeta"),
                );
                let user_script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                    WKUserScript::alloc(mtm),
                    &NSString::from_str(META_SCRIPT),
                    WKUserScriptInjectionTime::AtDocumentEnd,
                    true,
                    &meta_world,
                );
                ucc.addUserScript(&user_script);
            }
        }

        let frame = CGRect::ZERO;
        let webview = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };
        unsafe {
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setAllowsBackForwardNavigationGestures(!opts.register_chrome_bridge);
        }

        Self {
            view_id,
            webview,
            delegate,
            agent_world,
            meta_world,
            muted: Cell::new(false),
        }
    }

    pub fn from_existing_configuration(
        mtm: MainThreadMarker,
        view_id: u64,
        configuration: &WKWebViewConfiguration,
        callbacks: Rc<dyn EngineCallbacks>,
    ) -> Self {
        let delegate = GensengWebViewDelegate::new(mtm, view_id, callbacks, false);
        let agent_world =
            unsafe { WKContentWorld::worldWithName(&NSString::from_str("genseng-agent"), mtm) };
        let meta_world =
            unsafe { WKContentWorld::worldWithName(&NSString::from_str("genseng-meta"), mtm) };
        let ucc = unsafe { configuration.userContentController() };
        unsafe {
            ucc.removeScriptMessageHandlerForName_contentWorld(
                &NSString::from_str("gensengMeta"),
                &meta_world,
            );
            ucc.addScriptMessageHandlerWithReply_contentWorld_name(
                ProtocolObject::from_ref(&*delegate),
                &meta_world,
                &NSString::from_str("gensengMeta"),
            );
        }
        let webview = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), CGRect::ZERO, configuration)
        };
        unsafe {
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setAllowsBackForwardNavigationGestures(true);
        }
        Self {
            view_id,
            webview,
            delegate,
            agent_world,
            meta_world,
            muted: Cell::new(false),
        }
    }

    pub fn set_frame(&self, x: f64, y: f64, width: f64, height: f64) {
        set_webview_frame(&self.webview, x, y, width, height);
    }

    pub fn load_url(&self, raw_url: &str) {
        load_url_on(&self.webview, raw_url);
    }

    pub fn load_file_url(&self, path: &Path) {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let dir = path.parent().unwrap_or(path);
        let read_url = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
        unsafe {
            let _ = self
                .webview
                .loadFileURL_allowingReadAccessToURL(&url, &read_url);
        }
    }

    pub fn go_back(&self) {
        unsafe {
            let _ = self.webview.goBack();
        }
    }

    pub fn go_forward(&self) {
        unsafe {
            let _ = self.webview.goForward();
        }
    }

    pub fn reload(&self, ignore_cache: bool) {
        unsafe {
            if ignore_cache {
                let _ = self.webview.reloadFromOrigin();
            } else {
                let _ = self.webview.reload();
            }
        }
    }

    pub fn stop_loading(&self) {
        unsafe { self.webview.stopLoading() };
    }

    pub fn is_loading(&self) -> bool {
        unsafe { self.webview.isLoading() }
    }

    pub fn can_go_back(&self) -> bool {
        unsafe { self.webview.canGoBack() }
    }

    pub fn can_go_forward(&self) -> bool {
        unsafe { self.webview.canGoForward() }
    }

    pub fn current_url(&self) -> String {
        unsafe { self.webview.URL() }
            .and_then(|u| u.absoluteString().map(|s| s.to_string()))
            .unwrap_or_default()
    }

    pub fn current_title(&self) -> String {
        unsafe { self.webview.title() }
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    pub fn zoom(&self) -> f64 {
        unsafe { self.webview.pageZoom() }
    }

    pub fn set_zoom(&self, zoom: f64) {
        let clamped = zoom.clamp(0.5, 3.0) as CGFloat;
        unsafe { self.webview.setPageZoom(clamped) };
    }

    pub fn find_in_page<F>(&self, mtm: MainThreadMarker, text: &str, on_done: F)
    where
        F: Fn(bool) + 'static,
    {
        find_in_webview(&self.webview, mtm, text, on_done);
    }

    pub fn export_pdf<F>(&self, mtm: MainThreadMarker, on_done: F)
    where
        F: Fn(Result<Vec<u8>, String>) + 'static,
    {
        let cfg = unsafe { WKPDFConfiguration::new(mtm) };
        let block = RcBlock::new(move |data: *mut NSData, err: *mut NSError| {
            if !err.is_null() {
                let msg = unsafe { (&*err).localizedDescription().to_string() };
                on_done(Err(msg));
            } else if data.is_null() {
                on_done(Err("No PDF data produced".to_string()));
            } else {
                let bytes = unsafe { (&*data).to_vec() };
                on_done(Ok(bytes));
            }
        });
        unsafe {
            self.webview
                .createPDFWithConfiguration_completionHandler(Some(&cfg), &block);
        }
    }

    pub fn print_page(&self, mtm: MainThreadMarker, window: Option<&NSWindow>) {
        print_webview(&self.webview, mtm, window);
    }

    pub fn eval_page_js<F>(&self, script: &str, on_done: F)
    where
        F: Fn(Result<String, String>) + 'static,
    {
        eval_page_js_on(&self.webview, script, on_done);
    }

    pub fn eval_agent_js<F>(&self, script: &str, on_done: F)
    where
        F: Fn(Result<String, String>) + 'static,
    {
        eval_js_in_world_on(&self.webview, script, &self.agent_world, on_done);
    }

    pub fn eval_js_in_world<F>(&self, script: &str, world: &WKContentWorld, on_done: F)
    where
        F: Fn(Result<String, String>) + 'static,
    {
        eval_js_in_world_on(&self.webview, script, world, on_done);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.set(muted);
        if muted {
            unsafe {
                self.webview.pauseAllMediaPlaybackWithCompletionHandler(None);
            }
        }
        let js = format!(
            "document.querySelectorAll('audio,video').forEach(el => {{ el.muted = {}; }})",
            if muted { "true" } else { "false" }
        );
        self.eval_js_in_world(&js, &self.meta_world, |_| {});
    }

    pub fn revoke_media_capture(&self) {
        unsafe {
            self.webview
                .setCameraCaptureState_completionHandler(WKMediaCaptureState::None, None);
            self.webview
                .setMicrophoneCaptureState_completionHandler(WKMediaCaptureState::None, None);
        }
    }

    pub fn start_download_url(&self, raw_url: &str) {
        if let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(raw_url)) {
            let req = NSURLRequest::requestWithURL(&ns_url);
            let retained_delegate = self.delegate.retain();
            let block = RcBlock::new(move |dl: NonNull<WKDownload>| {
                let dl_ref = unsafe { dl.as_ref() };
                unsafe { dl_ref.setDelegate(Some(ProtocolObject::from_ref(&*retained_delegate))) };
            });
            unsafe {
                self.webview
                    .startDownloadUsingRequest_completionHandler(&req, &block);
            }
        }
    }

    pub fn resume_download<F>(&self, resume_data: &[u8], on_resumed: F)
    where
        F: Fn(u64, Retained<WKDownload>) + 'static,
    {
        resume_download(&self.webview, resume_data, &self.delegate, on_resumed);
    }

    pub fn close_and_detach(&self) {
        unsafe {
            self.webview.stopLoading();
            self.webview.setNavigationDelegate(None);
            self.webview.setUIDelegate(None);
        }
        self.webview.removeFromSuperview();
        let _ = &self.delegate;
    }
}

pub fn set_webview_frame(webview: &WKWebView, x: f64, y: f64, width: f64, height: f64) {
    let rect = CGRect::new(
        objc2_core_foundation::CGPoint::new(x, y),
        objc2_core_foundation::CGSize::new(width.max(0.0), height.max(0.0)),
    );
    webview.setFrame(rect);
}

pub fn load_url_on(webview: &WKWebView, raw_url: &str) {
    if let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(raw_url)) {
        let req = NSURLRequest::requestWithURL(&ns_url);
        unsafe {
            let _ = webview.loadRequest(&req);
        }
    }
}

pub fn eval_page_js_on<F>(webview: &WKWebView, script: &str, on_done: F)
where
    F: Fn(Result<String, String>) + 'static,
{
    let page_world = unsafe { WKContentWorld::pageWorld(MainThreadMarker::new().unwrap()) };
    eval_js_in_world_on(webview, script, &page_world, on_done);
}

pub fn eval_js_in_world_on<F>(
    webview: &WKWebView,
    script: &str,
    world: &WKContentWorld,
    on_done: F,
) where
    F: Fn(Result<String, String>) + 'static,
{
    let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
        if !err.is_null() {
            let msg = unsafe { (&*err).localizedDescription().to_string() };
            on_done(Err(msg));
        } else if res.is_null() {
            on_done(Ok("null".to_string()));
        } else {
            let obj = unsafe { &*res };
            if let Some(ns_str) = obj.downcast_ref::<NSString>() {
                on_done(Ok(ns_str.to_string()));
            } else if let Some(num) = obj.downcast_ref::<NSNumber>() {
                if obj.class().name() == c"__NSCFBoolean" {
                    on_done(Ok(if num.boolValue() { "true" } else { "false" }.to_string()));
                } else {
                    on_done(Ok(num.stringValue().to_string()));
                }
            } else {
                on_done(Ok(format!("{obj:?}")));
            }
        }
    });
    unsafe {
        webview.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(script),
            None,
            world,
            Some(&block),
        );
    }
}

pub fn find_in_webview<F>(webview: &WKWebView, mtm: MainThreadMarker, text: &str, on_done: F)
where
    F: Fn(bool) + 'static,
{
    if text.is_empty() {
        eval_page_js_on(webview, "window.getSelection?.()?.removeAllRanges?.()", |_| {});
        return;
    }
    let cfg = unsafe { WKFindConfiguration::new(mtm) };
    let block = RcBlock::new(move |result: NonNull<WKFindResult>| {
        let found = unsafe { result.as_ref().matchFound() };
        on_done(found);
    });
    unsafe {
        webview.findString_withConfiguration_completionHandler(
            &NSString::from_str(text),
            Some(&cfg),
            &block,
        );
    }
}

pub fn print_webview(webview: &WKWebView, _mtm: MainThreadMarker, window: Option<&NSWindow>) {
    let info = NSPrintInfo::sharedPrintInfo();
    let op: Retained<NSPrintOperation> = unsafe { webview.printOperationWithPrintInfo(&info) };
    if let Some(win) = window {
        unsafe {
            op.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                win,
                None,
                None,
                std::ptr::null_mut(),
            );
        }
    } else {
        let _ = op.runOperation();
    }
}

pub fn create_data_store(mtm: MainThreadMarker, kind: SessionKind) -> Retained<WKWebsiteDataStore> {
    unsafe {
        match kind {
            SessionKind::PersistentDefault => WKWebsiteDataStore::defaultDataStore(mtm),
            SessionKind::PrivateEphemeral
            | SessionKind::IsolatedNoJs
            | SessionKind::AgentEphemeral => WKWebsiteDataStore::nonPersistentDataStore(mtm),
        }
    }
}

pub fn clear_website_data<F>(
    mtm: MainThreadMarker,
    store: &WKWebsiteDataStore,
    origin_hosts: Option<Vec<String>>,
    on_done: F,
) where
    F: Fn() + 'static,
{
    let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
    let store_retained = store.retain();
    if let Some(hosts) = origin_hosts {
        let on_done_rc = Rc::new(on_done);
        let block = RcBlock::new(move |records: NonNull<NSArray<WKWebsiteDataRecord>>| {
            let arr = unsafe { records.as_ref() };
            let mut matched: Vec<Retained<WKWebsiteDataRecord>> = Vec::new();
            for i in 0..arr.len() {
                let rec = arr.objectAtIndex(i);
                let name = unsafe { rec.displayName() }.to_string();
                if hosts.iter().any(|h| h == &name || name.ends_with(&format!(".{h}"))) {
                    matched.push(rec);
                }
            }
            let del_arr = NSArray::from_retained_slice(&matched);
            let done_cb = Rc::clone(&on_done_rc);
            let inner = RcBlock::new(move || {
                done_cb();
            });
            let types_inner = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(MainThreadMarker::new().unwrap()) };
            unsafe {
                store_retained.removeDataOfTypes_forDataRecords_completionHandler(
                    &types_inner,
                    &del_arr,
                    &inner,
                );
            }
        });
        unsafe { store.fetchDataRecordsOfTypes_completionHandler(&types, &block) };
    } else {
        let epoch = objc2_foundation::NSDate::distantPast();
        let block = RcBlock::new(move || {
            on_done();
        });
        unsafe {
            store.removeDataOfTypes_modifiedSince_completionHandler(&types, &epoch, &block);
        }
    }
}

pub fn download_progress(download: &WKDownload) -> (u64, u64) {
    let progress: Retained<NSProgress> = unsafe { msg_send![download, progress] };
    let completed = u64::try_from(progress.completedUnitCount()).unwrap_or(0);
    let total = u64::try_from(progress.totalUnitCount()).unwrap_or(0);
    (completed, total)
}

pub fn cancel_download<F>(download: &WKDownload, on_resume_data: F)
where
    F: Fn(Option<Vec<u8>>) + 'static,
{
    let block = RcBlock::new(move |data: *mut NSData| {
        let bytes = if data.is_null() {
            None
        } else {
            Some(unsafe { (&*data).to_vec() })
        };
        on_resume_data(bytes);
    });
    unsafe { download.cancel(Some(&block)) };
}

pub fn get_store_cookies<F>(store: &WKWebsiteDataStore, on_done: F)
where
    F: Fn(Vec<(String, String, String)>) + 'static,
{
    let cookie_store = unsafe { store.httpCookieStore() };
    let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
        let arr = unsafe { cookies.as_ref() };
        let mut out = Vec::with_capacity(arr.len());
        for i in 0..arr.len() {
            let c = arr.objectAtIndex(i);
            let name = c.name().to_string();
            let value = c.value().to_string();
            let domain = c.domain().to_string();
            out.push((name, value, domain));
        }
        on_done(out);
    });
    unsafe { cookie_store.getAllCookies(&block) };
}

pub fn resume_download<F>(
    webview: &WKWebView,
    resume_data: &[u8],
    delegate: &GensengWebViewDelegate,
    on_resumed: F,
) where
    F: Fn(u64, Retained<WKDownload>) + 'static,
{
    let data = NSData::with_bytes(resume_data);
    let retained_delegate = delegate.retain();
    let block = RcBlock::new(move |dl: NonNull<WKDownload>| {
        let dl_ref = unsafe { dl.as_ref() };
        let dl_ptr = dl_ref as *const WKDownload as usize;
        let download_id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::SeqCst);
        retained_delegate
            .ivars()
            .download_ids
            .borrow_mut()
            .insert(dl_ptr, download_id);
        unsafe { dl_ref.setDelegate(Some(ProtocolObject::from_ref(&*retained_delegate))) };
        on_resumed(download_id, dl_ref.retain());
    });
    unsafe {
        webview.resumeDownloadFromResumeData_completionHandler(&data, &block);
    }
}
