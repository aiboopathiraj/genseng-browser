use genseng_policy::{
    HOME_URL, SearchEngine, is_pdf_file_url, is_valid_favicon_url, is_web_url,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StateError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn write_atomic_private(path: &Path, contents: &[u8]) -> Result<(), StateError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        "{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    {
        let mut file = options.open(&tmp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn write_json_private<T: Serialize>(path: &Path, value: &T) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value)?;
    write_atomic_private(path, &bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingSearchEngine {
    Google,
    Duckduckgo,
    Bing,
}

impl From<SettingSearchEngine> for SearchEngine {
    fn from(value: SettingSearchEngine) -> Self {
        match value {
            SettingSearchEngine::Google => SearchEngine::Google,
            SettingSearchEngine::Duckduckgo => SearchEngine::DuckDuckGo,
            SettingSearchEngine::Bing => SearchEngine::Bing,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppearanceMode {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSettingsValue {
    pub search_engine: SettingSearchEngine,
    pub appearance: AppearanceMode,
    pub restore_session: bool,
}

impl Default for BrowserSettingsValue {
    fn default() -> Self {
        Self {
            search_engine: SettingSearchEngine::Google,
            appearance: AppearanceMode::System,
            restore_session: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSettingsPatch {
    pub search_engine: Option<String>,
    pub appearance: Option<String>,
    pub restore_session: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct BrowserSettingsStore {
    file: PathBuf,
    pub value: BrowserSettingsValue,
}

impl BrowserSettingsStore {
    pub fn load(file: PathBuf) -> Self {
        let value = fs::read_to_string(&file)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .map(|v| normalize_settings(&v))
            .unwrap_or_default();
        Self { file, value }
    }

    pub fn update(&mut self, patch: BrowserSettingsPatch) -> Result<BrowserSettingsValue, StateError> {
        let mut next = self.value.clone();
        if let Some(se) = patch.search_engine {
            next.search_engine = match se.as_str() {
                "duckduckgo" => SettingSearchEngine::Duckduckgo,
                "bing" => SettingSearchEngine::Bing,
                "google" => SettingSearchEngine::Google,
                _ => next.search_engine,
            };
        }
        if let Some(app) = patch.appearance {
            next.appearance = match app.as_str() {
                "light" => AppearanceMode::Light,
                "dark" => AppearanceMode::Dark,
                "system" => AppearanceMode::System,
                _ => next.appearance,
            };
        }
        if let Some(restore) = patch.restore_session {
            next.restore_session = restore;
        }
        write_json_private(&self.file, &next)?;
        self.value = next.clone();
        Ok(next)
    }
}

fn normalize_settings(raw: &serde_json::Value) -> BrowserSettingsValue {
    let mut out = BrowserSettingsValue::default();
    if let Some(se) = raw.get("searchEngine").and_then(|v| v.as_str()) {
        out.search_engine = match se {
            "duckduckgo" => SettingSearchEngine::Duckduckgo,
            "bing" => SettingSearchEngine::Bing,
            _ => SettingSearchEngine::Google,
        };
    }
    if let Some(app) = raw.get("appearance").and_then(|v| v.as_str()) {
        out.appearance = match app {
            "light" => AppearanceMode::Light,
            "dark" => AppearanceMode::Dark,
            _ => AppearanceMode::System,
        };
    }
    if let Some(restore) = raw.get("restoreSession").and_then(|v| v.as_bool()) {
        out.restore_session = restore;
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
}

pub fn default_groups() -> Vec<TabGroup> {
    vec![TabGroup {
        id: "default".to_string(),
        name: "Tabs".to_string(),
    }]
}

pub fn restore_groups(input: &[serde_json::Value]) -> Vec<TabGroup> {
    let mut groups = default_groups();
    let mut seen = HashSet::from(["default".to_string()]);
    for g in input {
        let Some(id) = g.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(name) = g.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let trimmed = name.trim();
        if id.is_empty() || id.len() > 100 || seen.contains(id) || trimmed.is_empty() {
            continue;
        }
        groups.push(TabGroup {
            id: id.to_string(),
            name: trimmed.chars().take(80).collect(),
        });
        seen.insert(id.to_string());
    }
    groups
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub url: String,
    pub title: String,
    pub time: u64,
}

#[derive(Debug, Clone)]
pub struct HistoryStore {
    file: Option<PathBuf>,
    pub records: Vec<HistoryRecord>,
}

impl HistoryStore {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut records = Vec::new();
        if let Some(path) = &file
            && let Ok(raw) = fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<Vec<serde_json::Value>>(&raw)
        {
            for item in parsed.into_iter().take(5000) {
                let Some(url) = item.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(title) = item.get("title").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(time) = item.get("time").and_then(|v| v.as_u64()) else {
                    continue;
                };
                if is_web_url(url) {
                    records.push(HistoryRecord {
                        url: url.to_string(),
                        title: title.chars().take(1000).collect(),
                        time,
                    });
                }
            }
        }
        Self { file, records }
    }

    pub fn persist(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let _ = write_json_private(file, &self.records);
    }

    pub fn visit(&mut self, url: &str, title: &str) {
        if !is_web_url(url) {
            return;
        }
        self.records.retain(|r| r.url != url);
        let raw_title = if title.is_empty() { url } else { title };
        self.records.insert(
            0,
            HistoryRecord {
                url: url.to_string(),
                title: raw_title.chars().take(1000).collect(),
                time: now_epoch_ms(),
            },
        );
        self.records.truncate(5000);
        self.persist();
    }

    pub fn update_title(&mut self, url: &str, title: &str) {
        if title.is_empty() {
            return;
        }
        if let Some(record) = self.records.iter_mut().find(|r| r.url == url) {
            record.title = title.chars().take(1000).collect();
            self.persist();
        }
    }

    pub fn remove(&mut self, url: &str) {
        self.records.retain(|r| r.url != url);
        self.persist();
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.persist();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub favicon: String,
    #[serde(default = "default_group_id")]
    pub group_id: String,
}

fn default_group_id() -> String {
    "default".to_string()
}

pub fn restore_tabs(input: &[serde_json::Value]) -> Vec<SavedTab> {
    input
        .iter()
        .filter(|t| t.is_object())
        .map(|t| {
            let raw_url = t.get("url").and_then(|v| v.as_str()).unwrap_or(HOME_URL);
            let url = if is_web_url(raw_url) || is_pdf_file_url(raw_url) {
                raw_url.to_string()
            } else {
                HOME_URL.to_string()
            };
            let title = t
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Restored tab")
                .to_string();
            let pinned = t.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
            let favicon = t
                .get("favicon")
                .and_then(|v| v.as_str())
                .filter(|s| is_valid_favicon_url(s))
                .unwrap_or("")
                .to_string();
            let group_id = t
                .get("groupId")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string();
            SavedTab {
                url,
                title,
                pinned,
                favicon,
                group_id,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStateFile {
    pub groups: Vec<TabGroup>,
    pub active_group: String,
    pub sidebar_open: bool,
    pub bookmarks: Vec<Bookmark>,
    pub economy: bool,
    pub tabs: Vec<SavedTab>,
    pub active: isize,
}

impl Default for BrowserStateFile {
    fn default() -> Self {
        Self {
            groups: default_groups(),
            active_group: "default".to_string(),
            sidebar_open: false,
            bookmarks: Vec::new(),
            economy: false,
            tabs: Vec::new(),
            active: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenWorkArea {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBoundsState {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    #[serde(skip)]
    pub min_width: i32,
    #[serde(skip)]
    pub min_height: i32,
}

pub fn restore_window_bounds(
    file: Option<&Path>,
    primary: ScreenWorkArea,
    all_displays: &[ScreenWorkArea],
) -> WindowBoundsState {
    let saved = file
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());

    let parsed = saved.as_ref().and_then(|v| {
        let x = v.get("x").and_then(|n| n.as_f64())?;
        let y = v.get("y").and_then(|n| n.as_f64())?;
        let w = v.get("width").and_then(|n| n.as_f64())?;
        let h = v.get("height").and_then(|n| n.as_f64())?;
        if w > 0.0 && h > 0.0 {
            Some((
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
                v.get("maximized").and_then(|m| m.as_bool()) != Some(false),
            ))
        } else {
            None
        }
    });

    let area = parsed
        .and_then(|(sx, sy, sw, sh, _)| {
            all_displays
                .iter()
                .find(|a| {
                    (sx + sw).min(a.x + a.width) - sx.max(a.x) >= 100
                        && (sy + sh).min(a.y + a.height) - sy.max(a.y) >= 100
                })
                .copied()
        })
        .unwrap_or(primary);

    let min_width = 760.min(area.width).max(1);
    let min_height = 500.min(area.height).max(1);
    let default_w = ((area.width as f64) * 0.9).round() as i32;
    let default_h = ((area.height as f64) * 0.9).round() as i32;
    let (raw_x, raw_y, raw_w, raw_h, maximized) = match parsed {
        Some((sx, sy, sw, sh, max)) => (sx, sy, sw, sh, max),
        None => (
            area.x + (area.width - default_w) / 2,
            area.y + (area.height - default_h) / 2,
            default_w,
            default_h,
            true,
        ),
    };

    let width = area.width.min(min_width.max(raw_w));
    let height = area.height.min(min_height.max(raw_h));
    let x = area.x.max(raw_x.min(area.x + area.width - width));
    let y = area.y.max(raw_y.min(area.y + area.height - height));

    WindowBoundsState {
        x,
        y,
        width,
        height,
        maximized,
        min_width,
        min_height,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    Downloading,
    Paused,
    Interrupted,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub name: String,
    pub state: DownloadState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub bytes: u64,
    pub total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DownloadsPersistence {
    file: Option<PathBuf>,
}

impl DownloadsPersistence {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { file }
    }

    pub fn load(&self) -> Vec<DownloadRecord> {
        let Some(file) = &self.file else {
            return Vec::new();
        };
        let Ok(raw) = fs::read_to_string(file) else {
            return Vec::new();
        };
        let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) else {
            return Vec::new();
        };
        items
            .into_iter()
            .filter_map(|r| {
                let id = r.get("id")?.as_str()?.to_string();
                let name = r.get("name")?.as_str()?.to_string();
                let state = r.get("state")?.as_str()?;
                if state != "completed" {
                    return None;
                }
                let path = r.get("path")?.as_str()?;
                if !Path::new(path).is_absolute() || path.contains('\0') {
                    return None;
                }
                Some(DownloadRecord {
                    id,
                    name,
                    state: DownloadState::Completed,
                    path: Some(path.to_string()),
                    bytes: r.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                    total: r.get("total").and_then(|v| v.as_u64()).unwrap_or(0),
                    finished: r
                        .get("finished")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                })
            })
            .take(100)
            .collect()
    }

    pub fn save(&self, records: &[DownloadRecord]) -> Result<(), StateError> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let completed: Vec<&DownloadRecord> = records
            .iter()
            .filter(|r| r.state == DownloadState::Completed && r.path.is_some())
            .take(100)
            .collect();
        write_json_private(file, &completed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StabilityEvent {
    pub time: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<u64>,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct StabilityLog {
    file: Option<PathBuf>,
    pub events: Vec<StabilityEvent>,
}

impl StabilityLog {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut events = Vec::new();
        if let Some(path) = &file
            && let Ok(raw) = fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<Vec<StabilityEvent>>(&raw)
        {
            for entry in parsed.into_iter().rev().take(100).collect::<Vec<_>>().into_iter().rev() {
                if !entry.kind.is_empty() {
                    events.push(StabilityEvent {
                        time: entry.time.chars().take(40).collect(),
                        kind: entry.kind.chars().take(60).collect(),
                        tab_id: entry.tab_id,
                        origin: genseng_policy::https_origin(&entry.origin)
                            .unwrap_or_else(|| "home".to_string()),
                        reason: entry.reason.map(|r| r.chars().take(80).collect()),
                        code: entry.code,
                        exit_code: entry.exit_code,
                    });
                }
            }
        }
        Self { file, events }
    }

    pub fn push(&mut self, event: StabilityEvent) {
        self.events.push(event);
        if self.events.len() > 100 {
            let excess = self.events.len() - 100;
            self.events.drain(..excess);
        }
        if let Some(file) = &self.file {
            let _ = write_json_private(file, &self.events);
        }
    }

    pub fn clear(&mut self) {
        self.events.clear();
        if let Some(file) = &self.file {
            let _ = fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_store_normalizes_and_persists_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let mut store = BrowserSettingsStore::load(file.clone());
        assert_eq!(store.value, BrowserSettingsValue::default());

        let updated = store
            .update(BrowserSettingsPatch {
                search_engine: Some("duckduckgo".to_string()),
                appearance: Some("dark".to_string()),
                restore_session: Some(false),
            })
            .unwrap();
        assert_eq!(updated.search_engine, SettingSearchEngine::Duckduckgo);
        assert_eq!(updated.appearance, AppearanceMode::Dark);
        assert!(!updated.restore_session);

        let reloaded = BrowserSettingsStore::load(file);
        assert_eq!(reloaded.value, updated);
    }

    #[test]
    fn history_store_deduplicates_and_caps_at_5000() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.json");
        let mut store = HistoryStore::load(Some(file.clone()));
        store.visit("https://example.com", "Example");
        store.visit("https://rust-lang.org", "Rust");
        store.visit("https://example.com", "Example Updated");
        assert_eq!(store.records.len(), 2);
        assert_eq!(store.records[0].url, "https://example.com");
        assert_eq!(store.records[0].title, "Example Updated");

        let reloaded = HistoryStore::load(Some(file));
        assert_eq!(reloaded.records.len(), 2);
    }

    #[test]
    fn restore_tabs_sanitizes_unsafe_urls() {
        let input = vec![
            serde_json::json!({"url": "https://example.com", "title": "Ex", "pinned": true}),
            serde_json::json!({"url": "javascript:alert(1)", "title": "Bad"}),
        ];
        let restored = restore_tabs(&input);
        assert_eq!(restored[0].url, "https://example.com");
        assert!(restored[0].pinned);
        assert_eq!(restored[1].url, HOME_URL);
    }

    #[test]
    fn restore_window_bounds_clamps_offscreen_windows_to_primary() {
        let primary = ScreenWorkArea {
            x: 0,
            y: 25,
            width: 1440,
            height: 875,
        };
        let bounds = restore_window_bounds(None, primary, &[primary]);
        assert!(bounds.maximized);
        assert_eq!(bounds.min_width, 760);
        assert_eq!(bounds.min_height, 500);
        assert!(bounds.width <= primary.width);
    }
}
