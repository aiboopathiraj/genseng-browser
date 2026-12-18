use genseng_state::{AppearanceMode, ScreenWorkArea};
use objc2::MainThreadMarker;
use objc2::msg_send;
use objc2::runtime::{AnyClass, Bool};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSScreen,
    NSWorkspace,
};
use objc2_foundation::{NSArray, NSBundle, NSString, NSURL};
use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

pub fn user_data_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("Genseng")
}

pub fn downloads_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Downloads")
    })
}

pub struct SingleInstanceLock {
    _file: File,
}

impl SingleInstanceLock {
    pub fn acquire(user_data: &Path) -> Option<Self> {
        let _ = fs::create_dir_all(user_data);
        let lock_path = user_data.join(".genseng.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
            .ok()?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            Some(Self { _file: file })
        } else {
            None
        }
    }
}

pub fn apply_appearance(mtm: MainThreadMarker, mode: AppearanceMode) {
    let app = NSApplication::sharedApplication(mtm);
    unsafe {
        match mode {
            AppearanceMode::System => app.setAppearance(None),
            AppearanceMode::Light => {
                let appearance = NSAppearance::appearanceNamed(NSAppearanceNameAqua);
                app.setAppearance(appearance.as_deref());
            }
            AppearanceMode::Dark => {
                let appearance = NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua);
                app.setAppearance(appearance.as_deref());
            }
        }
    }
}

pub fn all_screen_work_areas(mtm: MainThreadMarker) -> (ScreenWorkArea, Vec<ScreenWorkArea>) {
    let screens = NSScreen::screens(mtm);
    let mut areas = Vec::new();
    for i in 0..screens.len() {
        let scr = screens.objectAtIndex(i);
        let frame = scr.visibleFrame();
        areas.push(ScreenWorkArea {
            x: frame.origin.x.round() as i32,
            y: frame.origin.y.round() as i32,
            width: frame.size.width.round() as i32,
            height: frame.size.height.round() as i32,
        });
    }
    let primary = NSScreen::mainScreen(mtm)
        .map(|s| {
            let f = s.visibleFrame();
            ScreenWorkArea {
                x: f.origin.x.round() as i32,
                y: f.origin.y.round() as i32,
                width: f.size.width.round() as i32,
                height: f.size.height.round() as i32,
            }
        })
        .or_else(|| areas.first().copied())
        .unwrap_or(ScreenWorkArea {
            x: 0,
            y: 25,
            width: 1440,
            height: 875,
        });
    if areas.is_empty() {
        areas.push(primary);
    }
    (primary, areas)
}

pub fn open_external_url(url: &str) -> bool {
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return false;
    };
    let ws = NSWorkspace::sharedWorkspace();
    ws.openURL(&ns_url)
}

pub fn open_path_with_default_app(path: &Path) -> Result<(), String> {
    let ns_url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let ws = NSWorkspace::sharedWorkspace();
    if ws.openURL(&ns_url) {
        Ok(())
    } else {
        Err("Could not open file. Use Show in Finder to choose an application.".to_string())
    }
}

pub fn reveal_in_finder(path: &Path) {
    let ns_url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let arr = NSArray::from_retained_slice(&[ns_url]);
    let ws = NSWorkspace::sharedWorkspace();
    ws.activateFileViewerSelectingURLs(&arr);
}

pub fn bundle_info() -> (bool, bool, Option<String>) {
    let bundle = NSBundle::mainBundle();
    let path = bundle.bundlePath().to_string();
    let is_packaged = path.ends_with(".app");
    let in_applications = path.starts_with("/Applications/") || path.contains("/Applications/");
    let id = bundle.bundleIdentifier().map(|s| s.to_string());
    (is_packaged, in_applications, id)
}

pub fn is_default_browser() -> bool {
    let ws = NSWorkspace::sharedWorkspace();
    let (_, _, Some(bundle_id)) = bundle_info() else {
        return false;
    };
    let Some(http_url) = NSURL::URLWithString(&NSString::from_str("http://example.com")) else {
        return false;
    };
    let Some(https_url) = NSURL::URLWithString(&NSString::from_str("https://example.com")) else {
        return false;
    };
    let check = |url: &NSURL| -> bool {
        let Some(app_url) = ws.URLForApplicationToOpenURL(url) else {
            return false;
        };
        let Some(app_bundle) = NSBundle::bundleWithURL(&app_url) else {
            return false;
        };
        app_bundle
            .bundleIdentifier()
            .is_some_and(|id| id.to_string() == bundle_id)
    };
    check(&http_url) && check(&https_url)
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSSetDefaultHandlerForURLScheme(
        in_url_scheme: *const std::ffi::c_void,
        in_handler_bundle_id: *const std::ffi::c_void,
    ) -> i32;
}

pub fn request_default_browser() -> (bool, String) {
    let (is_packaged, in_applications, bundle_id) = bundle_info();
    if !is_packaged {
        return (
            false,
            "Install the built Genseng.app in Applications and launch it before making it the default browser.".to_string(),
        );
    }
    if !in_applications {
        return (
            false,
            "Move Genseng.app to Applications and launch it there, then try again.".to_string(),
        );
    }
    if is_default_browser() {
        return (
            false,
            "Genseng is already your default browser for HTTP and HTTPS.".to_string(),
        );
    }
    let Some(bid) = bundle_id else {
        return (
            false,
            "Bundle identifier unavailable for default browser registration.".to_string(),
        );
    };
    let cf_http = objc2_core_foundation::CFString::from_str("http");
    let cf_https = objc2_core_foundation::CFString::from_str("https");
    let cf_bid = objc2_core_foundation::CFString::from_str(&bid);
    let r_http = unsafe {
        LSSetDefaultHandlerForURLScheme(
            objc2_core_foundation::CFRetained::as_ptr(&cf_http).as_ptr() as *const std::ffi::c_void,
            objc2_core_foundation::CFRetained::as_ptr(&cf_bid).as_ptr() as *const std::ffi::c_void,
        )
    };
    let r_https = unsafe {
        LSSetDefaultHandlerForURLScheme(
            objc2_core_foundation::CFRetained::as_ptr(&cf_https).as_ptr() as *const std::ffi::c_void,
            objc2_core_foundation::CFRetained::as_ptr(&cf_bid).as_ptr() as *const std::ffi::c_void,
        )
    };
    let ok = r_http == 0 && r_https == 0;
    let msg = if ok {
        "Confirm Genseng in the macOS prompt. You can verify the selection in Default web browser settings.".to_string()
    } else {
        "macOS did not confirm both schemes. Select Genseng in the Default web browser setting after installing and launching the app.".to_string()
    };
    (r_http == 0 || r_https == 0, msg)
}

/// Checks and requests macOS TCC camera/microphone consent via AVFoundation runtime lookup.
pub fn ensure_native_media_access(need_audio: bool, need_video: bool) -> bool {
    let fw = c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation";
    unsafe {
        libc::dlopen(fw.as_ptr(), libc::RTLD_LAZY);
    }
    let Some(av_cls) = AnyClass::get(c"AVCaptureDevice") else {
        return true;
    };
    // AVMediaType constants are NSString* identifiers "soun" / "vide".
    let check_one = |media_type: &str| -> bool {
        let ns_type = NSString::from_str(media_type);
        let status: isize =
            unsafe { msg_send![av_cls, authorizationStatusForMediaType: &*ns_type] };
        // AVAuthorizationStatusAuthorized = 3, NotDetermined = 0
        if status == 3 {
            return true;
        }
        if status != 0 {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let block = block2::RcBlock::new(move |granted: Bool| {
            let _ = tx.send(granted.as_bool());
        });
        unsafe {
            let _: () = msg_send![av_cls, requestAccessForMediaType: &*ns_type, completionHandler: &*block];
        }
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap_or(false)
    };

    if need_audio && !check_one("soun") {
        return false;
    }
    if need_video && !check_one("vide") {
        return false;
    }
    true
}

pub fn resident_memory_mib() -> f64 {
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [u32; 2],
        system_time: [u32; 2],
        policy: i32,
        suspend_count: i32,
    }
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: i32,
            task_info_out: *mut MachTaskBasicInfo,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }
    const MACH_TASK_BASIC_INFO: i32 = 20;
    let mut info = MachTaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: [0, 0],
        system_time: [0, 0],
        policy: 0,
        suspend_count: 0,
    };
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
    let rc = unsafe { task_info(mach_task_self(), MACH_TASK_BASIC_INFO, &mut info, &mut count) };
    if rc == 0 {
        (info.resident_size as f64) / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

pub fn os_version_string() -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        let rel = unsafe { CStr::from_ptr(uts.release.as_ptr()) };
        rel.to_string_lossy().into_owned()
    } else {
        "unknown".to_string()
    }
}

pub fn sibling_mcp_binary_path() -> String {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("genseng-mcp");
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "genseng-mcp".to_string()
}

pub fn focus_current_app() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

