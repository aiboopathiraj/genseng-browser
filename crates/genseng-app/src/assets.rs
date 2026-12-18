use genseng_engine::SchemeAsset;

pub const CHROME_URL: &str = "genseng-ui://chrome/chrome.html";
pub const HOME_UI_URL: &str = "genseng-ui://chrome/home.html";
pub const AGENT_HOME_UI_URL: &str = "genseng-ui://chrome/agent-home.html";
pub const DOWNLOADS_UI_URL: &str = "genseng-ui://chrome/downloads.html";

pub fn resolve_ui_asset(raw_url: &str) -> Option<SchemeAsset> {
    let path = raw_url.split(['?', '#']).next()?;
    let rel = path.strip_prefix("genseng-ui://chrome/")?;
    let (mime, bytes): (&str, &[u8]) = match rel {
        "chrome.html" => ("text/html; charset=utf-8", include_bytes!("../assets/chrome.html")),
        "chrome.css" => ("text/css; charset=utf-8", include_bytes!("../assets/chrome.css")),
        "chrome.js" => (
            "application/javascript; charset=utf-8",
            include_bytes!("../assets/chrome.js"),
        ),
        "tab-layout.js" => (
            "application/javascript; charset=utf-8",
            include_bytes!("../assets/tab-layout.js"),
        ),
        "preload-chrome.js" => (
            "application/javascript; charset=utf-8",
            include_bytes!("../assets/preload-chrome.js"),
        ),
        "home.html" => ("text/html; charset=utf-8", include_bytes!("../assets/home.html")),
        "home.css" => ("text/css; charset=utf-8", include_bytes!("../assets/home.css")),
        "agent-home.html" => (
            "text/html; charset=utf-8",
            include_bytes!("../assets/agent-home.html"),
        ),
        "downloads.html" => (
            "text/html; charset=utf-8",
            include_bytes!("../assets/downloads.html"),
        ),
        "downloads.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../assets/downloads.css"),
        ),
        "downloads.js" => (
            "application/javascript; charset=utf-8",
            include_bytes!("../assets/downloads.js"),
        ),
        "preload-downloads.js" => (
            "application/javascript; charset=utf-8",
            include_bytes!("../assets/preload-downloads.js"),
        ),
        _ => return None,
    };
    Some(SchemeAsset {
        mime_type: mime.to_string(),
        bytes: bytes.to_vec(),
    })
}
