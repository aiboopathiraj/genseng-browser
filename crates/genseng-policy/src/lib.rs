use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;
use thiserror::Error;
use url::{Url, form_urlencoded};

pub const HOME_URL: &str = "genseng:home";

const PROTECTED_HOSTS: &[&str] = &[
    "colab.research.google.com",
    "accounts.google.com",
    "aistudio.google.com",
    "console.cloud.google.com",
];

const RISKY_EXTENSIONS: &[&str] = &[
    ".app",
    ".command",
    ".sh",
    ".bash",
    ".zsh",
    ".pkg",
    ".dmg",
    ".scpt",
    ".workflow",
    ".terminal",
    ".js",
    ".py",
    ".jar",
    ".exe",
    ".bat",
    ".cmd",
    ".ps1",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchEngine {
    Google,
    DuckDuckGo,
    Bing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpeningTarget {
    Deny,
    Background,
    Popup,
    Tab,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("Only HTTP and HTTPS addresses are supported.")]
    UnsupportedScheme,
    #[error("Choose a PDF file.")]
    InvalidPdfInput,
    #[error("Only local PDF files are supported.")]
    UnsupportedPdfScheme,
    #[error("Choose a local .pdf file.")]
    InvalidPdfPath,
    #[error("PDF is missing, unreadable, or not a valid PDF file.")]
    UnreadableOrInvalidPdf,
}

pub fn is_web_url(text: &str) -> bool {
    let Ok(parsed) = Url::parse(text) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && parsed.has_host()
}

pub fn web_target_no_credentials(value: &str) -> Option<String> {
    let parsed = Url::parse(value).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(parsed.into())
}

pub fn address_url(raw: &str, search_engine: SearchEngine) -> Result<String, PolicyError> {
    let text = raw.trim();
    if text.is_empty() || text == HOME_URL {
        return Ok(HOME_URL.to_string());
    }
    if is_web_url(text) {
        return Ok(text.to_string());
    }
    if has_scheme_prefix(text) && !starts_with_localhost_port(text) {
        return Err(PolicyError::UnsupportedScheme);
    }
    if !text.chars().any(char::is_whitespace)
        && (text.contains('.') || is_localhost_like(text))
    {
        let scheme = if text.starts_with("localhost") {
            "http"
        } else {
            "https"
        };
        let candidate = format!("{scheme}://{text}");
        if is_web_url(&candidate) {
            return Ok(candidate);
        }
    }
    let encoded: String = form_urlencoded::byte_serialize(text.as_bytes()).collect();
    let prefix = match search_engine {
        SearchEngine::Google => "https://www.google.com/search?q=",
        SearchEngine::DuckDuckGo => "https://duckduckgo.com/?q=",
        SearchEngine::Bing => "https://www.bing.com/search?q=",
    };
    Ok(format!("{prefix}{encoded}"))
}

fn has_scheme_prefix(text: &str) -> bool {
    let Some((prefix, _)) = text.split_once(':') else {
        return false;
    };
    let mut chars = prefix.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn starts_with_localhost_port(text: &str) -> bool {
    let Some(rest) = text.get(0..9).filter(|s| s.eq_ignore_ascii_case("localhost")).and(text.get(9..)) else {
        return false;
    };
    rest.strip_prefix(':')
        .and_then(|after| after.chars().next())
        .is_some_and(|c| c.is_ascii_digit())
}

fn is_localhost_like(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("localhost") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') {
        return true;
    }
    if let Some(after_colon) = rest.strip_prefix(':') {
        let digits: String = after_colon
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            return false;
        }
        let remainder = &after_colon[digits.len()..];
        return remainder.is_empty() || remainder.starts_with('/');
    }
    false
}

pub fn is_protected_host(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    PROTECTED_HOSTS.contains(&host)
}

pub fn can_navigate(target: &str, source: &str) -> bool {
    if is_web_url(target) {
        return true;
    }
    let (Ok(target_url), Ok(source_url)) = (Url::parse(target), Url::parse(source)) else {
        return false;
    };
    target_url.scheme() == "blob"
        && is_web_url(source_url.as_str())
        && target_url.origin() == source_url.origin()
}

pub fn https_origin(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() == "https" && parsed.has_host() {
        Some(parsed.origin().ascii_serialization())
    } else {
        None
    }
}

pub fn http_or_https_origin(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() {
        Some(parsed.origin().ascii_serialization())
    } else {
        None
    }
}

pub fn opening_target(
    target_url: &str,
    source_url: &str,
    background_disposition: bool,
    features_raw: &str,
) -> OpeningTarget {
    if target_url != "about:blank" && !can_navigate(target_url, source_url) {
        return OpeningTarget::Deny;
    }
    if background_disposition {
        return OpeningTarget::Background;
    }
    let features: HashMap<String, String> = features_raw
        .to_ascii_lowercase()
        .split(',')
        .filter_map(|part| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (k, v) = trimmed.split_once('=').unwrap_or((trimmed, "yes"));
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    let popup = features
        .get("popup")
        .is_some_and(|v| !matches!(v.as_str(), "0" | "no" | "false"));
    if popup || features.contains_key("width") || features.contains_key("height") {
        OpeningTarget::Popup
    } else {
        OpeningTarget::Tab
    }
}

pub fn is_pdf_file_url(value: &str) -> bool {
    let Ok(parsed) = Url::parse(value) else {
        return false;
    };
    if parsed.scheme() != "file" || parsed.has_host() || parsed.query().is_some() {
        return false;
    }
    let Ok(file_path) = parsed.to_file_path() else {
        return false;
    };
    file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

fn strip_fragment(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    parsed.set_fragment(None);
    Some(parsed.into())
}

#[derive(Debug, Default)]
pub struct PdfAllowlist {
    allowed_base_urls: HashSet<String>,
}

impl PdfAllowlist {
    pub fn authorize(&mut self, input: &str) -> Result<String, PolicyError> {
        let mut fragment: Option<String> = None;
        let path_buf = if input.starts_with("file:") {
            if !is_pdf_file_url(input) {
                return Err(PolicyError::UnsupportedPdfScheme);
            }
            let parsed = Url::parse(input).map_err(|_| PolicyError::UnsupportedPdfScheme)?;
            fragment = parsed.fragment().map(str::to_string);
            parsed
                .to_file_path()
                .map_err(|_| PolicyError::UnsupportedPdfScheme)?
        } else {
            Path::new(input).to_path_buf()
        };

        if !path_buf.is_absolute()
            || !path_buf
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            return Err(PolicyError::InvalidPdfPath);
        }

        validate_pdf_file(&path_buf)?;
        let mut url = Url::from_file_path(&path_buf).map_err(|_| PolicyError::InvalidPdfPath)?;
        let base: String = url.clone().into();
        self.allowed_base_urls.insert(base);
        if let Some(frag) = fragment {
            url.set_fragment(Some(&frag));
        }
        Ok(url.into())
    }

    pub fn accepts(&self, value: &str) -> bool {
        if !is_pdf_file_url(value) {
            return false;
        }
        let Some(base) = strip_fragment(value) else {
            return false;
        };
        self.allowed_base_urls.contains(&base)
    }

    pub fn can_navigate(&self, target: &str, source: &str) -> bool {
        if !self.accepts(source) || !self.accepts(target) {
            return false;
        }
        strip_fragment(source) == strip_fragment(target)
    }

    pub fn clear(&mut self) {
        self.allowed_base_urls.clear();
    }
}

pub fn validate_pdf_file(path: &Path) -> Result<(), PolicyError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc_o_nonblock());
    }
    let mut file = options
        .open(path)
        .map_err(|_| PolicyError::UnreadableOrInvalidPdf)?;
    let meta = file
        .metadata()
        .map_err(|_| PolicyError::UnreadableOrInvalidPdf)?;
    if !meta.is_file() {
        return Err(PolicyError::UnreadableOrInvalidPdf);
    }
    let mut header = [0u8; 1024];
    let n = file
        .read(&mut header)
        .map_err(|_| PolicyError::UnreadableOrInvalidPdf)?;
    if !header[..n].windows(5).any(|w| w == b"%PDF-") {
        return Err(PolicyError::UnreadableOrInvalidPdf);
    }
    Ok(())
}

#[cfg(unix)]
fn libc_o_nonblock() -> i32 {
    // O_NONBLOCK on macOS is 0x0004.
    #[cfg(target_os = "macos")]
    {
        0x0004
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

pub fn is_risky_download(path: &Path, unix_mode: Option<u32>) -> bool {
    let ext_risky = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .is_some_and(|ext| RISKY_EXTENSIONS.contains(&ext.as_str()));
    let exec_bit = unix_mode.is_some_and(|mode| (mode & 0o111) != 0);
    ext_risky || exec_bit
}

pub fn is_valid_favicon_url(url: &str) -> bool {
    if url.len() >= 65536 {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https:") || lower.starts_with("http:") || lower.starts_with("data:image/")
}

pub fn sanitize_user_agent(user_agent: &str) -> String {
    user_agent
        .split_whitespace()
        .filter(|token| {
            let lower = token.to_ascii_lowercase();
            !(lower.starts_with("genseng/")
                || lower.starts_with("genseng-browser/")
                || lower.starts_with("gensengbrowser/"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabLayout {
    pub visible: Vec<u64>,
    pub width: f64,
    pub widths: Vec<f64>,
    pub compact: bool,
    pub hidden: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabPresentation {
    pub compact: bool,
    pub show_title: bool,
    pub show_icon: bool,
    pub show_fallback: bool,
}

pub fn tab_layout(width: f64, ids: &[u64], _active: Option<u64>, pinned: &[u64]) -> TabLayout {
    let pins: HashSet<u64> = pinned.iter().copied().collect();
    let normal_count = ids.iter().filter(|id| !pins.contains(id)).count().max(1) as f64;
    let gap_total = (ids.len().saturating_sub(1) as f64) * 2.0;
    let available = width.max(0.0) - (pins.len() as f64) * 40.0 - gap_total;
    let size = (available / normal_count).clamp(48.0, 240.0);
    let widths = ids
        .iter()
        .map(|id| if pins.contains(id) { 40.0 } else { size })
        .collect();
    TabLayout {
        visible: ids.to_vec(),
        width: size,
        widths,
        compact: size < 92.0,
        hidden: 0,
    }
}

pub fn tab_presentation(
    pinned: bool,
    loading: bool,
    width: f64,
    has_icon: bool,
) -> TabPresentation {
    let compact = pinned || width < 92.0;
    TabPresentation {
        compact,
        show_title: !compact,
        show_icon: !loading && has_icon,
        show_fallback: loading || !has_icon,
    }
}

pub fn reorder_tabs<T, F>(items: &mut Vec<T>, id_of: F, id: u64, before_id: Option<u64>) -> bool
where
    F: Fn(&T) -> u64,
{
    let Some(from) = items.iter().position(|item| id_of(item) == id) else {
        return false;
    };
    if before_id == Some(id) {
        return false;
    }
    if let Some(target) = before_id
        && !items.iter().any(|item| id_of(item) == target)
    {
        return false;
    }
    let tab = items.remove(from);
    let to = match before_id {
        None => items.len(),
        Some(target) => items
            .iter()
            .position(|item| id_of(item) == target)
            .unwrap_or(items.len()),
    };
    items.insert(to, tab);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn address_url_handles_home_urls_localhost_schemes_and_search() {
        assert_eq!(address_url("", SearchEngine::Google).unwrap(), HOME_URL);
        assert_eq!(
            address_url("genseng:home", SearchEngine::Google).unwrap(),
            HOME_URL
        );
        assert_eq!(
            address_url("https://example.com/a", SearchEngine::Google).unwrap(),
            "https://example.com/a"
        );
        assert_eq!(
            address_url("localhost:3000/test", SearchEngine::Google).unwrap(),
            "http://localhost:3000/test"
        );
        assert_eq!(
            address_url("example.org", SearchEngine::Google).unwrap(),
            "https://example.org"
        );
        assert_eq!(
            address_url("rust browser", SearchEngine::DuckDuckGo).unwrap(),
            "https://duckduckgo.com/?q=rust+browser"
        );
        for unsafe_input in [
            "javascript:alert(1)",
            "data:text/html,unsafe",
            "file:///etc/passwd",
        ] {
            assert_eq!(
                address_url(unsafe_input, SearchEngine::Google),
                Err(PolicyError::UnsupportedScheme)
            );
        }
    }

    #[test]
    fn opening_target_matches_window_policy() {
        assert_eq!(
            opening_target("file:///etc/passwd", "https://example.com", false, ""),
            OpeningTarget::Deny
        );
        assert_eq!(
            opening_target("https://example.com/b", "https://example.com", true, ""),
            OpeningTarget::Background
        );
        assert_eq!(
            opening_target(
                "/auth",
                "https://example.com",
                false,
                "popup,width=480,height=400"
            ),
            OpeningTarget::Deny
        );
        assert_eq!(
            opening_target(
                "https://example.com/auth",
                "https://example.com",
                false,
                "popup,width=480,height=400"
            ),
            OpeningTarget::Popup
        );
        assert_eq!(
            opening_target(
                "about:blank",
                "https://example.com",
                false,
                "popup=no,noopener"
            ),
            OpeningTarget::Tab
        );
    }

    #[test]
    fn pdf_allowlist_checks_magic_header_and_same_file_fragment_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("sample.pdf");
        std::fs::write(&pdf_path, b"%PDF-1.7\n1 0 obj\n").unwrap();

        let bad_path = dir.path().join("fake.pdf");
        std::fs::write(&bad_path, b"not a pdf").unwrap();

        let mut allowlist = PdfAllowlist::default();
        assert_eq!(
            allowlist.authorize(bad_path.to_str().unwrap()),
            Err(PolicyError::UnreadableOrInvalidPdf)
        );
        let url = allowlist.authorize(pdf_path.to_str().unwrap()).unwrap();
        assert!(allowlist.accepts(&url));
        let with_hash = format!("{url}#page=2");
        assert!(allowlist.can_navigate(&with_hash, &url));
    }

    #[test]
    fn risky_download_detects_extensions_and_executable_bits() {
        assert!(is_risky_download(Path::new("/tmp/run.sh"), Some(0o644)));
        assert!(is_risky_download(Path::new("/tmp/tool"), Some(0o755)));
        assert!(!is_risky_download(Path::new("/tmp/notes.txt"), Some(0o644)));
    }

    #[test]
    fn tab_layout_and_reorder_preserve_behavior() {
        let layout = tab_layout(900.0, &[1, 2, 3], Some(2), &[1]);
        assert_eq!(layout.widths[0], 40.0);
        assert_eq!(layout.widths[1], 240.0);

        let mut tabs = vec![10, 20, 30, 40];
        assert!(reorder_tabs(&mut tabs, |x| *x, 40, Some(20)));
        assert_eq!(tabs, vec![10, 40, 20, 30]);
        assert!(reorder_tabs(&mut tabs, |x| *x, 10, None));
        assert_eq!(tabs, vec![40, 20, 30, 10]);
        assert!(!reorder_tabs(&mut tabs, |x| *x, 20, Some(20)));
    }

    #[test]
    fn sanitize_user_agent_strips_app_tokens() {
        let cleaned = sanitize_user_agent("Mozilla/5.0 Genseng/0.1.0 Safari/537.36");
        assert_eq!(cleaned, "Mozilla/5.0 Safari/537.36");
    }

    #[test]
    fn temp_non_pdf_named_file_fails_validation() {
        let file = NamedTempFile::new().unwrap();
        let mut f = file.reopen().unwrap();
        writeln!(f, "%PDF-1.4").unwrap();
        // Fails because path does not end with .pdf
        let mut allowlist = PdfAllowlist::default();
        assert_eq!(
            allowlist.authorize(file.path().to_str().unwrap()),
            Err(PolicyError::InvalidPdfPath)
        );
    }
}
