use serde::Serialize;
use std::collections::HashSet;
use url::Url;

pub fn safe_origin(value: &str) -> Option<String> {
    let parsed = Url::parse(value).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() {
        Some(parsed.origin().ascii_serialization())
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureKind {
    Response,
    NetworkError,
    PermissionRequest,
    ConsoleSignal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureEntry {
    pub elapsed_ms: u64,
    pub kind: CaptureKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grpc_status: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
}

impl CaptureEntry {
    fn is_important(&self) -> bool {
        matches!(
            self.kind,
            CaptureKind::NetworkError | CaptureKind::ConsoleSignal
        ) || self.http_status.is_some_and(|s| s >= 400)
            || self.grpc_status.is_some_and(|g| g > 0)
            || (self.kind == CaptureKind::PermissionRequest && self.allowed == Some(false))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureSnapshot {
    pub started_ms: Option<u64>,
    pub active: bool,
    pub dropped: usize,
    pub events: Vec<CaptureEntry>,
    pub limitations: &'static str,
}

const VALID_TYPES: &[&str] = &[
    "mainFrame",
    "subFrame",
    "stylesheet",
    "script",
    "image",
    "font",
    "object",
    "xhr",
    "ping",
    "cspReport",
    "media",
    "webSocket",
    "other",
];

const VALID_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

const VALID_PERMISSIONS: &[&str] = &[
    "media",
    "notifications",
    "geolocation",
    "clipboard-read",
    "clipboard-sanitized-write",
    "pointerLock",
    "keyboardLock",
    "storage-access",
    "top-level-storage-access",
    "speaker-selection",
    "fullscreen",
];

#[derive(Debug, Clone)]
pub struct CompatibilityCapture {
    limit: usize,
    duration_ms: u64,
    ids: HashSet<u64>,
    entries: Vec<CaptureEntry>,
    started_ms: Option<u64>,
    stopped_ms: Option<u64>,
    dropped: usize,
}

impl Default for CompatibilityCapture {
    fn default() -> Self {
        Self::new(300, 120_000)
    }
}

impl CompatibilityCapture {
    pub fn new(limit: usize, duration_ms: u64) -> Self {
        Self {
            limit,
            duration_ms,
            ids: HashSet::new(),
            entries: Vec::new(),
            started_ms: None,
            stopped_ms: None,
            dropped: 0,
        }
    }

    pub fn reset(&mut self) {
        self.ids.clear();
        self.entries.clear();
        self.started_ms = None;
        self.stopped_ms = None;
        self.dropped = 0;
    }

    pub fn start(&mut self, tab_id: u64, now_ms: u64) {
        self.ids.clear();
        self.ids.insert(tab_id);
        self.entries.clear();
        self.started_ms = Some(now_ms);
        self.stopped_ms = None;
        self.dropped = 0;
    }

    pub fn is_active(&self, now_ms: u64) -> bool {
        match (self.started_ms, self.stopped_ms) {
            (Some(started), None) => now_ms.saturating_sub(started) < self.duration_ms,
            _ => false,
        }
    }

    pub fn stop(&mut self, now_ms: u64) {
        if self.started_ms.is_some() && self.stopped_ms.is_none() {
            self.stopped_ms = Some(now_ms);
        }
    }

    pub fn follow(&mut self, parent_id: u64, child_id: u64, now_ms: u64) {
        if self.is_active(now_ms) && self.ids.contains(&parent_id) {
            self.ids.insert(child_id);
        }
    }

    fn accepts(&self, tab_id: u64, now_ms: u64) -> bool {
        self.is_active(now_ms) && self.ids.contains(&tab_id)
    }

    fn push_entry(&mut self, mut entry: CaptureEntry, now_ms: u64) {
        let started = self.started_ms.unwrap_or(now_ms);
        entry.elapsed_ms = now_ms.saturating_sub(started);
        if self.entries.len() >= self.limit {
            self.dropped += 1;
            if !entry.is_important() {
                return;
            }
            let pos = self
                .entries
                .iter()
                .position(|e| !e.is_important())
                .unwrap_or(0);
            self.entries.remove(pos);
        }
        self.entries.push(entry);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_request(
        &mut self,
        tab_id: u64,
        now_ms: u64,
        url: &str,
        method: &str,
        resource_type: &str,
        http_status: Option<u16>,
        grpc_status: Option<u8>,
        network_error: Option<&str>,
    ) {
        if !self.accepts(tab_id, now_ms) {
            return;
        }
        let Some(destination) = safe_origin(url) else {
            return;
        };
        let is_err = network_error.is_some();
        let norm_method = if VALID_METHODS.contains(&method) {
            method
        } else {
            "OTHER"
        };
        let norm_type = if VALID_TYPES.contains(&resource_type) {
            resource_type
        } else {
            "other"
        };
        let sanitized_err = network_error.map(|e| {
            if let Some(rest) = e.strip_prefix("net::ERR_")
                && !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                e.to_string()
            } else {
                "UNCLASSIFIED".to_string()
            }
        });
        let entry = CaptureEntry {
            elapsed_ms: 0,
            kind: if is_err {
                CaptureKind::NetworkError
            } else {
                CaptureKind::Response
            },
            destination: Some(destination),
            method: Some(norm_method.to_string()),
            resource_type: Some(norm_type.to_string()),
            http_status: http_status.filter(|s| (100..=599).contains(s)),
            network_error: sanitized_err,
            grpc_status: grpc_status.filter(|g| *g <= 16),
            permission: None,
            allowed: None,
            signal: None,
        };
        self.push_entry(entry, now_ms);
    }

    pub fn record_permission(&mut self, tab_id: u64, now_ms: u64, permission: &str, allowed: bool) {
        if !self.accepts(tab_id, now_ms) {
            return;
        }
        let perm = if VALID_PERMISSIONS.contains(&permission) {
            permission
        } else {
            "other"
        };
        self.push_entry(
            CaptureEntry {
                elapsed_ms: 0,
                kind: CaptureKind::PermissionRequest,
                destination: None,
                method: None,
                resource_type: None,
                http_status: None,
                network_error: None,
                grpc_status: None,
                permission: Some(perm.to_string()),
                allowed: Some(allowed),
                signal: None,
            },
            now_ms,
        );
    }

    pub fn record_console(&mut self, tab_id: u64, now_ms: u64, message: &str) {
        if !self.accepts(tab_id, now_ms) {
            return;
        }
        let lower = message.to_ascii_lowercase();
        let signal = if lower.contains("permission denied") || lower.contains("permission_denied") {
            Some("PERMISSION_DENIED")
        } else if lower.contains("unauthenticated") {
            Some("UNAUTHENTICATED")
        } else if lower.contains("blocked by cors policy") {
            Some("CORS_BLOCKED")
        } else {
            None
        };
        if let Some(sig) = signal {
            self.push_entry(
                CaptureEntry {
                    elapsed_ms: 0,
                    kind: CaptureKind::ConsoleSignal,
                    destination: None,
                    method: None,
                    resource_type: None,
                    http_status: None,
                    network_error: None,
                    grpc_status: None,
                    permission: None,
                    allowed: None,
                    signal: Some(sig.to_string()),
                },
                now_ms,
            );
        }
    }

    pub fn snapshot(&self, now_ms: u64) -> CaptureSnapshot {
        CaptureSnapshot {
            started_ms: self.started_ms,
            active: self.is_active(now_ms),
            dropped: self.dropped,
            events: self.entries.clone(),
            limitations: "No headers, bodies, URL paths, queries, cookies or API keys are exported. Application errors inside HTTP 200 bodies and requests without a matching page ID may be absent. A permission prompt denial does not establish the cause of a server denial.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_capture_strips_paths_and_queries_and_retains_errors() {
        let mut cap = CompatibilityCapture::new(2, 120_000);
        cap.start(1, 1000);
        cap.record_request(
            1,
            1010,
            "https://api.example.com/v1/secret?key=DO_NOT_EXPORT",
            "GET",
            "xhr",
            Some(200),
            None,
            None,
        );
        cap.record_request(
            1,
            1020,
            "https://api.example.com/v1/ok",
            "GET",
            "xhr",
            Some(200),
            None,
            None,
        );
        cap.record_request(
            1,
            1030,
            "https://api.example.com/deny?key=DO_NOT_EXPORT",
            "POST",
            "xhr",
            Some(403),
            Some(7),
            None,
        );
        let snap = cap.snapshot(1040);
        let json = serde_json::to_string(&snap).unwrap();
        assert!(!json.contains("DO_NOT_EXPORT"));
        assert!(!json.contains("/deny"));
        assert_eq!(snap.dropped, 1);
        assert!(snap.events.iter().any(|e| e.http_status == Some(403) && e.grpc_status == Some(7)));
    }
}
