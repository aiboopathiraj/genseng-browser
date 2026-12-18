# Architecture Guide

Genseng Browser splits browser policy, persistence, engine bindings, MCP transport, and macOS AppKit orchestration across eight focused crates inside a Cargo workspace.

## Workspace Crate Map

```
               ┌────────────────────────┐
               │      genseng-app       │  AppKit windows, menus, UI assets, self-tests
               └──────────┬─────────────┘
        ┌─────────┬───────┼───────┬──────────┬───────────┐
        ▼         ▼       ▼       ▼          ▼           ▼
genseng-engine genseng-core genseng-capture genseng-agent-proto
        │         │               │          │
        │         ▼               │          │   ┌──────────────┐
        │   genseng-state         │          └──▶│  genseng-mcp │ (standalone stdio binary)
        │         │               │              └──────────────┘
        └─────────┴───────┬───────┘
                          ▼
                    genseng-policy
```

### Crate Responsibilities

- **`genseng-policy`** (`crates/genseng-policy`): Address-bar URL normalization and search engine resolution (`address_url`), navigation guardrails (`can_navigate`, `opening_target`), protected host detection (`is_protected_host`), HTTPS origin parsing, local PDF path & `%PDF-` header allowlisting (`PdfAllowlist`), risky download checks (`is_risky_download`), and tab layout/reordering math (`tab_layout`, `reorder_tabs`).
- **`genseng-state`** (`crates/genseng-state`): Atomic `0o600` file persistence (`write_atomic_private`), settings store, tab group & tab restore sanitization, bounded history log (5,000 entries), downloads persistence (100 entries), stability event log (100 entries), and multi-display window bounds clamping (`restore_window_bounds`).
- **`genseng-capture`** (`crates/genseng-capture`): Privacy-preserving diagnostic capture (`CompatibilityCapture`) storing up to 300 entries over a 2-minute window while stripping paths, query strings, fragments, and credentials down to origin-only metadata.
- **`genseng-core`** (`crates/genseng-core`): Workspace and tab state machine (`WorkspaceModel`), Economy mode (`LIVE_BUDGET = 4`, unloading background tabs while protecting active, pinned, edited, protected, audible, media-granted, and active-download tabs), per-tab HTTPS permission grants (`PermissionGrants`), downloads state coordination (`DownloadsModel`), and quit safety (`QuitGuard`).
- **`genseng-agent-proto`** (`crates/genseng-agent-proto`): Schema validation for all 5 MCP tools (`validate_tool_call`), isolated-world DOM snapshot/interaction script generator (`agent_dom_script`), and private UNIX domain socket server/client (`AgentSocketServer`, `call_agent_socket`).
- **`genseng-mcp`** (`crates/genseng-mcp`): Standalone stdio JSON-RPC `2.0` MCP server binary shipped inside `Genseng.app/Contents/MacOS/genseng-mcp`. Connects to an active Agent Workspace bridge descriptor without Node.js or external runtime dependencies.
- **`genseng-engine`** (`crates/genseng-engine`): Safe Rust wrappers around macOS `WKWebView` (`objc2-web-kit` & `objc2-app-kit`), managing `WKURLSchemeHandler` (`genseng-ui://`), `WKScriptMessageHandlerWithReply`, `WKDownloadDelegate`, `WKContentWorld` isolation, PDF export (`createPDFWithConfiguration`), and ephemeral/persistent `WKWebsiteDataStore` instances.
- **`genseng-app`** (`crates/genseng-app`): Native macOS AppKit shell (`GensengController`, `GensengAppDelegate`), application menu bar and keyboard shortcuts, native alerts/open/save panels (`dialogs.rs`), embedded HTML/CSS/JS chrome and downloads UI (`assets/`), Agent Workspace orchestration (`agent.rs`), and CLI self-test harness (`selftest.rs`).

## Key Design & Runtime Invariants

### 1. Re-entrant `RefCell` Safety Across AppKit and WebKit

`GensengController` stores shared multi-window state in `Rc<RefCell<SharedAppState>>` on the main thread. AppKit and WebKit methods frequently invoke delegates synchronously within the same call stack:

- `NSWindow::makeKeyAndOrderFront`, `NSWindow::zoom`, and `NSWindow::close` can synchronously fire `windowDidResize:`, `windowDidMove:`, or `windowWillClose:`.
- `WKWebView::loadRequest:` and `evaluateJavaScript:...` can synchronously dispatch navigation or script callbacks.

**Rule**: Never hold `self.state.borrow()` or `self.state.borrow_mut()` across AppKit window calls, `WKWebView` operations, or modal `NSAlert` dialogs. Extract lightweight cloned `Retained<NSWindow>` / `Retained<WKWebView>` handles inside a short scope, drop the borrow guard, and then execute AppKit/WebKit calls.

### 2. Three Isolated `WKContentWorld` Contexts

Web views use separate WebKit script worlds:

- **`pageWorld`**: Untrusted website JavaScript. Regular website tabs set `register_chrome_bridge = false` so `window.webkit.messageHandlers.genseng` does not exist in page contexts.
- **`genseng-meta` (`meta_world`)**: Privileged content script observing favicons, muted media state, and form `input` dirty state (`edited`) without polluting page globals.
- **`genseng-agent` (`agent_world`)**: Dedicated execution world for Agent Workspace snapshots, click/fill resolution, and reference storage (`window.__gensengAgentRefs`).

### 3. Chrome Layering & Native Window Drag

Each browser window stacks the full-window HTML toolbar/tabs view (`chrome_view`) under the active tab's `WKWebView` subview inside `NSWindow::contentView`. In `NSView` bottom-left coordinates, the active tab frame occupies `(left, 0, width - left, height - top)`, leaving room for the top toolbar (`82 px`, or taller when settings/history panels open) and optional `220 px` group sidebar. Because `-webkit-app-region: drag` is unavailable in `WKWebView`, `chrome.js` forwards toolbar `mousedown` events over the native bridge to `NSWindow::performWindowDragWithEvent`.
