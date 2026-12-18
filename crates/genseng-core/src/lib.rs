use genseng_policy::{
    HOME_URL, https_origin, is_pdf_file_url, is_protected_host, is_valid_favicon_url, is_web_url,
    reorder_tabs, web_target_no_credentials,
};
use genseng_state::{
    Bookmark, BrowserSettingsValue, BrowserStateFile, DownloadRecord, DownloadState,
    DownloadsPersistence, HistoryRecord, SavedTab, TabGroup, default_groups, now_epoch_ms,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const LIVE_BUDGET: usize = 4;
pub const RECENTLY_CLOSED_LIMIT: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PermissionKey {
    tab_id: u64,
    top_origin: String,
    requester_origin: String,
}

#[derive(Debug, Default, Clone)]
pub struct PermissionGrants {
    values: HashMap<PermissionKey, HashSet<String>>,
}

impl PermissionGrants {
    fn key(tab_id: u64, top_url: &str, requesting_url: &str) -> Option<PermissionKey> {
        Some(PermissionKey {
            tab_id,
            top_origin: https_origin(top_url)?,
            requester_origin: https_origin(requesting_url)?,
        })
    }

    pub fn allows(
        &self,
        tab_id: u64,
        top_url: &str,
        permission: &str,
        requesting_url: &str,
        media_types: &[&str],
    ) -> bool {
        let Some(key) = Self::key(tab_id, top_url, requesting_url) else {
            return false;
        };
        if permission == "fullscreen" {
            return true;
        }
        let Some(set) = self.values.get(&key) else {
            return false;
        };
        if permission == "media" {
            if media_types.is_empty() {
                return set.contains("media:audio") && set.contains("media:video");
            }
            return media_types
                .iter()
                .all(|t| matches!(*t, "audio" | "video") && set.contains(&format!("media:{t}")));
        }
        set.contains(permission)
    }

    pub fn grant(
        &mut self,
        tab_id: u64,
        top_url: &str,
        permission: &str,
        requesting_url: &str,
        media_types: &[&str],
    ) {
        let Some(key) = Self::key(tab_id, top_url, requesting_url) else {
            return;
        };
        let entry = self.values.entry(key).or_default();
        if permission == "media" {
            let targets: &[&str] = if media_types.is_empty() {
                &["audio", "video"]
            } else {
                media_types
            };
            for t in targets {
                if matches!(*t, "audio" | "video") {
                    entry.insert(format!("media:{t}"));
                }
            }
        } else {
            entry.insert(permission.to_string());
        }
    }

    pub fn clear_tab(&mut self, tab_id: u64) {
        self.values.retain(|k, _| k.tab_id != tab_id);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenRequest {
    Url(String),
    Pdf(PathBuf),
    Html(PathBuf),
}

#[derive(Debug, Default)]
pub struct OpenRequestQueue {
    queue: VecDeque<OpenRequest>,
    pub ready: bool,
}

impl OpenRequestQueue {
    pub fn enqueue_url(&mut self, raw: &str) -> bool {
        let Some(url) = web_target_no_credentials(raw) else {
            return false;
        };
        self.push(OpenRequest::Url(url))
    }

    pub fn enqueue_file(&mut self, path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let lower = ext.to_ascii_lowercase();
        if lower == "pdf" {
            self.push(OpenRequest::Pdf(path.to_path_buf()))
        } else if matches!(lower.as_str(), "html" | "htm" | "xhtml") {
            self.push(OpenRequest::Html(path.to_path_buf()))
        } else {
            false
        }
    }

    fn push(&mut self, req: OpenRequest) -> bool {
        if self.queue.len() >= 100 {
            return false;
        }
        self.queue.push_back(req);
        true
    }

    pub fn drain_ready(&mut self) -> Vec<OpenRequest> {
        if !self.ready {
            return Vec::new();
        }
        self.queue.drain(..).collect()
    }
}

#[derive(Debug, Default)]
pub struct QuitGuard {
    pub approved: bool,
    pub in_flight: bool,
}

#[derive(Debug, Clone)]
pub struct TabModel {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub favicon_page_url: String,
    pub icon_navigation_url: String,
    pub group_id: String,
    pub pinned: bool,
    pub muted: bool,
    pub edited: bool,
    pub media_granted: bool,
    pub live: bool,
    pub loading: bool,
    pub audible: bool,
    pub closing: bool,
    pub unloading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub activate_after_unload_epoch: Option<u64>,
    pub last_used_ms: u64,
    pub error: String,
    pub console_errors: u64,
}

impl TabModel {
    pub fn new(id: u64, url: String, group_id: String) -> Self {
        Self {
            id,
            url,
            title: "New tab".to_string(),
            favicon: String::new(),
            favicon_page_url: String::new(),
            icon_navigation_url: String::new(),
            group_id,
            pinned: false,
            muted: false,
            edited: false,
            media_granted: false,
            live: false,
            loading: false,
            audible: false,
            closing: false,
            unloading: false,
            can_go_back: false,
            can_go_forward: false,
            activate_after_unload_epoch: None,
            last_used_ms: now_epoch_ms(),
            error: String::new(),
            console_errors: 0,
        }
    }

    pub fn start_favicon_navigation(&mut self, url: &str, current_url: &str) {
        let prev = origin_key(if !self.favicon_page_url.is_empty() {
            &self.favicon_page_url
        } else if !current_url.is_empty() {
            current_url
        } else {
            &self.url
        });
        let next = origin_key(url);
        if next.is_empty() || prev != next {
            self.favicon.clear();
            self.favicon_page_url.clear();
        }
        self.icon_navigation_url = url.to_string();
    }

    pub fn update_favicon(&mut self, icons: &[String], page_url: &str) -> bool {
        let current = origin_key(page_url);
        let pending = origin_key(if !self.icon_navigation_url.is_empty() {
            &self.icon_navigation_url
        } else {
            page_url
        });
        if current.is_empty() || current != pending {
            return false;
        }
        let Some(icon) = icons.iter().find(|u| is_valid_favicon_url(u)) else {
            return false;
        };
        self.favicon = icon.clone();
        self.favicon_page_url = page_url.to_string();
        true
    }
}

fn origin_key(url: &str) -> String {
    genseng_capture::safe_origin(url).unwrap_or_default()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedTabEntry {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub group_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadItemView {
    pub id: String,
    pub name: String,
    pub state: DownloadState,
    pub bytes: u64,
    pub total: u64,
    pub missing: bool,
    pub can_open: bool,
    pub active: bool,
    pub resumable: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadRuntimeEntry {
    pub record: DownloadRecord,
    pub owner_tab_id: Option<u64>,
    pub active: bool,
    pub resumable: bool,
    pub missing: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadsModel {
    persistence: DownloadsPersistence,
    pub entries: Vec<DownloadRuntimeEntry>,
}

impl DownloadsModel {
    pub fn load(file: Option<PathBuf>) -> Self {
        let persistence = DownloadsPersistence::new(file);
        let entries = persistence
            .load()
            .into_iter()
            .map(|record| DownloadRuntimeEntry {
                record,
                owner_tab_id: None,
                active: false,
                resumable: false,
                missing: false,
            })
            .collect();
        Self {
            persistence,
            entries,
        }
    }

    pub fn begin_download(
        &mut self,
        name: String,
        owner_tab_id: Option<u64>,
        total: u64,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let entry = DownloadRuntimeEntry {
            record: DownloadRecord {
                id: id.clone(),
                name,
                state: DownloadState::Downloading,
                path: None,
                bytes: 0,
                total,
                finished: None,
            },
            owner_tab_id,
            active: true,
            resumable: false,
            missing: false,
        };
        self.entries.insert(0, entry);
        let mut completed_seen = 0usize;
        self.entries.retain(|e| {
            if e.active {
                true
            } else {
                completed_seen += 1;
                completed_seen <= 100
            }
        });
        id
    }

    pub fn update_progress(&mut self, id: &str, bytes: u64, total: u64, state: DownloadState, resumable: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.record.id == id) {
            entry.record.bytes = bytes;
            entry.record.total = total;
            entry.record.state = state;
            entry.resumable = resumable;
        }
    }

    pub fn finish_download(&mut self, id: &str, state: DownloadState, saved_path: Option<PathBuf>) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.record.id == id) {
            entry.active = false;
            entry.resumable = false;
            entry.record.state = state;
            if state == DownloadState::Completed {
                if let Some(path) = saved_path.filter(|p| p.is_absolute()) {
                    entry.record.path = Some(path.to_string_lossy().into_owned());
                }
                entry.record.finished = Some(now_epoch_ms().to_string());
            }
        }
        self.persist();
    }

    pub fn persist(&self) {
        let records: Vec<DownloadRecord> = self.entries.iter().map(|e| e.record.clone()).collect();
        let _ = self.persistence.save(&records);
    }

    pub fn clear_history(&mut self) {
        self.entries.retain(|e| e.active);
        self.persist();
    }

    pub fn pending_count(&self) -> usize {
        self.entries.iter().filter(|e| e.active).count()
    }

    pub fn has_active_owner(&self, tab_id: u64) -> bool {
        self.entries.iter().any(|e| {
            e.active
                && e.owner_tab_id == Some(tab_id)
                && matches!(
                    e.record.state,
                    DownloadState::Downloading | DownloadState::Paused | DownloadState::Interrupted
                )
        })
    }

    pub fn mark_missing(&mut self, id: &str, missing: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.record.id == id) {
            entry.missing = missing;
        }
    }

    pub fn find(&self, id: &str) -> Option<&DownloadRuntimeEntry> {
        self.entries.iter().find(|e| e.record.id == id)
    }

    pub fn snapshot(&self) -> Vec<DownloadItemView> {
        self.entries
            .iter()
            .map(|e| DownloadItemView {
                id: e.record.id.clone(),
                name: e.record.name.clone(),
                state: e.record.state,
                bytes: e.record.bytes,
                total: e.record.total,
                missing: e.missing,
                can_open: e.record.state == DownloadState::Completed
                    && e.record.path.is_some()
                    && !e.missing,
                active: e.active,
                resumable: e.resumable,
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeTabView {
    pub id: u64,
    pub favicon: String,
    pub loading: bool,
    pub closing: bool,
    pub title: String,
    pub url: String,
    pub sleeping: bool,
    pub muted: bool,
    pub pinned: bool,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeStateSnapshot {
    pub private_mode: bool,
    pub groups: Vec<TabGroup>,
    pub active_group: String,
    pub sidebar_open: bool,
    pub history_open: bool,
    pub settings_open: bool,
    pub settings: BrowserSettingsValue,
    pub history: Vec<HistoryRecord>,
    pub tabs: Vec<ChromeTabView>,
    pub active: Option<u64>,
    pub url: String,
    pub back: bool,
    pub forward: bool,
    pub loading: bool,
    pub message: String,
    pub bookmarks: Vec<Bookmark>,
    pub downloads: Vec<DownloadItemView>,
    pub economy: bool,
    pub capturing: bool,
    pub live: usize,
    pub live_budget: usize,
    pub agent_enabled: bool,
}

#[derive(Debug)]
pub struct WorkspaceModel {
    pub window_id: String,
    pub private_mode: bool,
    pub secondary: bool,
    pub groups: Vec<TabGroup>,
    pub active_group: String,
    pub sidebar_open: bool,
    pub history_open: bool,
    pub settings_open: bool,
    pub tabs: Vec<TabModel>,
    pub active: Option<u64>,
    pub serial: u64,
    pub selection_epoch: u64,
    pub bookmarks: Vec<Bookmark>,
    pub economy: bool,
    pub message: String,
    pub quitting: bool,
    pub privacy_busy: bool,
    pub recently_closed: Vec<ClosedTabEntry>,
}

impl WorkspaceModel {
    pub fn new(window_id: String, private_mode: bool, secondary: bool) -> Self {
        Self {
            window_id,
            private_mode,
            secondary,
            groups: default_groups(),
            active_group: "default".to_string(),
            sidebar_open: false,
            history_open: false,
            settings_open: false,
            tabs: Vec::new(),
            active: None,
            serial: 0,
            selection_epoch: 0,
            bookmarks: Vec::new(),
            economy: false,
            message: "Ready".to_string(),
            quitting: false,
            privacy_busy: false,
            recently_closed: Vec::new(),
        }
    }

    pub fn current_tab(&self) -> Option<&TabModel> {
        let active_id = self.active?;
        self.tabs.iter().find(|t| t.id == active_id)
    }

    pub fn current_tab_mut(&mut self) -> Option<&mut TabModel> {
        let active_id = self.active?;
        self.tabs.iter_mut().find(|t| t.id == active_id)
    }

    pub fn tab_mut(&mut self, id: u64) -> Option<&mut TabModel> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn tab(&self, id: u64) -> Option<&TabModel> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn visible_tabs(&self) -> Vec<&TabModel> {
        let mut list: Vec<&TabModel> = self
            .tabs
            .iter()
            .filter(|t| t.group_id == self.active_group)
            .collect();
        list.sort_by_key(|t| !t.pinned);
        list
    }

    pub fn new_tab(&mut self, raw_url: &str, allowed_pdf: bool) -> u64 {
        self.serial += 1;
        let id = self.serial;
        let url = if is_web_url(raw_url) || (allowed_pdf && is_pdf_file_url(raw_url)) {
            raw_url.to_string()
        } else {
            HOME_URL.to_string()
        };
        self.tabs
            .push(TabModel::new(id, url, self.active_group.clone()));
        self.select_tab(id);
        id
    }

    pub fn select_tab(&mut self, id: u64) -> bool {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        if self.tabs[pos].closing {
            self.message = "This tab is closing.".to_string();
            return false;
        }
        self.selection_epoch += 1;
        if self.tabs[pos].unloading {
            self.tabs[pos].activate_after_unload_epoch = Some(self.selection_epoch);
            self.message = "Restoring tab…".to_string();
            return false;
        }
        self.active_group = self.tabs[pos].group_id.clone();
        self.active = Some(id);
        self.tabs[pos].last_used_ms = now_epoch_ms();
        true
    }

    pub fn finish_close(&mut self, id: u64) {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let removed = self.tabs.remove(index);
        if !self.quitting && removed.closing {
            let saved_url = if is_web_url(&removed.url) || is_pdf_file_url(&removed.url) {
                removed.url
            } else {
                HOME_URL.to_string()
            };
            self.recently_closed.push(ClosedTabEntry {
                url: saved_url,
                title: removed.title,
                pinned: removed.pinned,
                group_id: removed.group_id,
            });
            if self.recently_closed.len() > RECENTLY_CLOSED_LIMIT {
                self.recently_closed.remove(0);
            }
        }
        if self.quitting {
            return;
        }
        if self.tabs.is_empty() {
            self.new_tab(HOME_URL, false);
        } else if self.active == Some(id) {
            let remaining_ids: Vec<u64> = self.visible_tabs().into_iter().map(|t| t.id).collect();
            if let Some(&next_id) = remaining_ids.get(index.min(remaining_ids.len().saturating_sub(1))) {
                self.select_tab(next_id);
            } else {
                self.new_tab(HOME_URL, false);
            }
        }
    }

    pub fn reopen_closed(&mut self) -> Option<u64> {
        let saved = self.recently_closed.pop()?;
        let target_group = if self.groups.iter().any(|g| g.id == saved.group_id) {
            saved.group_id
        } else {
            self.active_group.clone()
        };
        self.active_group = target_group.clone();
        let id = self.new_tab(&saved.url, true);
        if let Some(tab) = self.tab_mut(id) {
            tab.pinned = saved.pinned;
            tab.title = saved.title;
            tab.group_id = target_group;
        }
        Some(id)
    }

    pub fn can_unload(&self, tab: &TabModel, downloads: &DownloadsModel) -> bool {
        Some(tab.id) != self.active
            && !tab.pinned
            && !is_protected_host(&tab.url)
            && !tab.edited
            && !tab.media_granted
            && !tab.closing
            && !tab.unloading
            && tab.live
            && !tab.loading
            && !tab.audible
            && !downloads.has_active_owner(tab.id)
    }

    pub fn unload_candidates(&self, downloads: &DownloadsModel, has_popups: bool) -> Vec<u64> {
        if !self.economy || has_popups {
            return Vec::new();
        }
        let live_count = self.tabs.iter().filter(|t| t.live && !t.unloading).count();
        let mut excess = live_count.saturating_sub(LIVE_BUDGET);
        if excess == 0 {
            return Vec::new();
        }
        let mut sorted: Vec<&TabModel> = self.tabs.iter().collect();
        sorted.sort_by_key(|t| t.last_used_ms);
        let mut out = Vec::new();
        for tab in sorted {
            if excess == 0 {
                break;
            }
            if self.can_unload(tab, downloads) {
                out.push(tab.id);
                excess -= 1;
            }
        }
        out
    }

    pub fn reorder_tab(&mut self, id: u64, before_id: Option<u64>) -> bool {
        reorder_tabs(&mut self.tabs, |t| t.id, id, before_id)
    }

    pub fn move_tab(&mut self, id: u64, delta: isize) -> bool {
        let list_ids: Vec<(u64, bool)> = self
            .visible_tabs()
            .into_iter()
            .map(|t| (t.id, t.pinned))
            .collect();
        let Some(index) = list_ids.iter().position(|(tid, _)| *tid == id) else {
            return false;
        };
        let next = index as isize + delta;
        if next < 0 || next >= list_ids.len() as isize {
            return false;
        }
        let next_idx = next as usize;
        if list_ids[index].1 != list_ids[next_idx].1 {
            return false;
        }
        let a = self.tabs.iter().position(|t| t.id == list_ids[index].0);
        let b = self.tabs.iter().position(|t| t.id == list_ids[next_idx].0);
        if let (Some(ia), Some(ib)) = (a, b) {
            self.tabs.swap(ia, ib);
            true
        } else {
            false
        }
    }

    pub fn cycle_tab(&mut self, forward: bool) -> Option<u64> {
        let ids: Vec<u64> = self.visible_tabs().into_iter().map(|t| t.id).collect();
        if ids.is_empty() {
            return None;
        }
        let current_idx = self
            .active
            .and_then(|aid| ids.iter().position(|id| *id == aid))
            .unwrap_or(0);
        let next_idx = if forward {
            (current_idx + 1) % ids.len()
        } else {
            (current_idx + ids.len() - 1) % ids.len()
        };
        let next_id = ids[next_idx];
        self.select_tab(next_id);
        Some(next_id)
    }

    pub fn create_group(&mut self, raw_name: &str) -> Option<String> {
        let name: String = raw_name.trim().chars().take(80).collect();
        if name.is_empty() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        self.groups.push(TabGroup {
            id: id.clone(),
            name,
        });
        self.active_group = id.clone();
        self.new_tab(HOME_URL, false);
        self.sidebar_open = true;
        Some(id)
    }

    pub fn rename_group(&mut self, id: &str, raw_name: &str) -> bool {
        let name: String = raw_name.trim().chars().take(80).collect();
        if name.is_empty() {
            return false;
        }
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
            group.name = name;
            true
        } else {
            false
        }
    }

    pub fn delete_group(&mut self, id: &str) -> bool {
        if id == "default" || !self.groups.iter().any(|g| g.id == id) {
            return false;
        }
        for tab in &mut self.tabs {
            if tab.group_id == id {
                tab.group_id = "default".to_string();
            }
        }
        self.groups.retain(|g| g.id != id);
        if self.active_group == id {
            self.active_group = "default".to_string();
        }
        true
    }

    pub fn select_group(&mut self, id: &str) -> bool {
        if !self.groups.iter().any(|g| g.id == id) {
            return false;
        }
        self.active_group = id.to_string();
        let first_id = self.visible_tabs().first().map(|t| t.id);
        if let Some(tid) = first_id {
            self.select_tab(tid);
        } else {
            self.new_tab(HOME_URL, false);
        }
        true
    }

    pub fn move_to_group(&mut self, tab_id: u64, group_id: &str) -> bool {
        if !self.groups.iter().any(|g| g.id == group_id) {
            return false;
        }
        let Some(tab) = self.tab_mut(tab_id) else {
            return false;
        };
        tab.group_id = group_id.to_string();
        if self.active == Some(tab_id) {
            let remaining = self.visible_tabs().first().map(|t| t.id);
            if let Some(tid) = remaining {
                self.select_tab(tid);
            } else {
                self.new_tab(HOME_URL, false);
            }
        }
        true
    }

    pub fn bookmark_current(&mut self) -> bool {
        let Some(tab) = self.current_tab() else {
            return false;
        };
        if !is_web_url(&tab.url) || self.bookmarks.iter().any(|b| b.url == tab.url) {
            return false;
        }
        self.bookmarks.push(Bookmark {
            url: tab.url.clone(),
            title: tab.title.clone(),
        });
        true
    }

    pub fn delete_bookmark(&mut self, url: &str) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|b| b.url != url);
        self.bookmarks.len() != before
    }

    pub fn to_state_file(&self) -> BrowserStateFile {
        let active = self
            .active
            .and_then(|aid| self.tabs.iter().position(|t| t.id == aid))
            .map(|idx| idx as isize)
            .unwrap_or(-1);
        BrowserStateFile {
            groups: self.groups.clone(),
            active_group: self.active_group.clone(),
            sidebar_open: self.sidebar_open,
            bookmarks: self.bookmarks.clone(),
            economy: self.economy,
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    url: if is_web_url(&t.url) || is_pdf_file_url(&t.url) {
                        t.url.clone()
                    } else {
                        HOME_URL.to_string()
                    },
                    title: t.title.clone(),
                    pinned: t.pinned,
                    favicon: t.favicon.clone(),
                    group_id: t.group_id.clone(),
                })
                .collect(),
            active,
        }
    }

    pub fn chrome_snapshot(
        &self,
        settings: &BrowserSettingsValue,
        history: &[HistoryRecord],
        downloads: &DownloadsModel,
        capturing: bool,
        agent_enabled: bool,
    ) -> ChromeStateSnapshot {
        let current = self.current_tab();
        let visible = self
            .visible_tabs()
            .into_iter()
            .map(|t| ChromeTabView {
                id: t.id,
                favicon: t.favicon.clone(),
                loading: t.loading,
                closing: t.closing,
                title: t.title.clone(),
                url: t.url.clone(),
                sleeping: !t.live,
                muted: t.muted,
                pinned: t.pinned,
                error: t.error.clone(),
            })
            .collect();

        ChromeStateSnapshot {
            private_mode: self.private_mode,
            groups: self.groups.clone(),
            active_group: self.active_group.clone(),
            sidebar_open: self.sidebar_open,
            history_open: self.history_open,
            settings_open: self.settings_open,
            settings: settings.clone(),
            history: if self.history_open {
                history.to_vec()
            } else {
                Vec::new()
            },
            tabs: visible,
            active: self.active,
            url: current.map(|t| t.url.clone()).unwrap_or_else(|| HOME_URL.to_string()),
            back: current.is_some_and(|t| t.can_go_back),
            forward: current.is_some_and(|t| t.can_go_forward),
            loading: current.is_some_and(|t| t.loading),
            message: self.message.clone(),
            bookmarks: self.bookmarks.clone(),
            downloads: downloads.snapshot(),
            economy: self.economy,
            capturing,
            live: self.tabs.iter().filter(|t| t.live).count(),
            live_budget: LIVE_BUDGET,
            agent_enabled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_grants_are_scoped_per_tab_top_and_requester_https_origin() {
        let mut grants = PermissionGrants::default();
        assert!(!grants.allows(1, "http://example.com", "geolocation", "http://example.com", &[]));
        grants.grant(1, "https://app.example.com/a", "media", "https://app.example.com/b", &["audio"]);
        assert!(grants.allows(1, "https://app.example.com/c", "media", "https://app.example.com/d", &["audio"]));
        assert!(!grants.allows(1, "https://app.example.com/c", "media", "https://app.example.com/d", &["video"]));
        assert!(!grants.allows(2, "https://app.example.com/c", "media", "https://app.example.com/d", &["audio"]));
        grants.clear_tab(1);
        assert!(!grants.allows(1, "https://app.example.com/c", "media", "https://app.example.com/d", &["audio"]));
    }

    #[test]
    fn economy_mode_protects_pinned_edited_protected_and_active_tabs() {
        let mut ws = WorkspaceModel::new("main".to_string(), false, false);
        ws.economy = true;
        let downloads = DownloadsModel::load(None);
        for i in 0..6 {
            let id = ws.new_tab(&format!("https://example.com/{i}"), false);
            if let Some(t) = ws.tab_mut(id) {
                t.live = true;
                t.last_used_ms = 100 + i;
            }
        }
        ws.tab_mut(1).unwrap().pinned = true;
        ws.tab_mut(2).unwrap().url = "https://colab.research.google.com/drive/1".to_string();
        ws.tab_mut(3).unwrap().edited = true;

        let victims = ws.unload_candidates(&downloads, false);
        assert_eq!(victims, vec![4, 5]);
    }

    #[test]
    fn reopen_closed_restores_url_title_and_pin() {
        let mut ws = WorkspaceModel::new("main".to_string(), false, false);
        let id = ws.new_tab("https://example.com/page", false);
        ws.tab_mut(id).unwrap().pinned = true;
        ws.tab_mut(id).unwrap().title = "Saved Page".to_string();
        ws.tab_mut(id).unwrap().closing = true;
        ws.finish_close(id);

        let reopened = ws.reopen_closed().unwrap();
        let tab = ws.tab(reopened).unwrap();
        assert_eq!(tab.url, "https://example.com/page");
        assert!(tab.pinned);
        assert_eq!(tab.title, "Saved Page");
    }
}
