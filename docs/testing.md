# Testing Guide

Genseng Browser is verified across three test layers covering pure Rust logic, cross-process session persistence, and live `AppKit` + `WKWebView` + `genseng-mcp` integration.

## 1. Pure Rust Unit & Protocol Tests

Runs fast headless unit and IPC tests across `genseng-policy`, `genseng-state`, `genseng-capture`, `genseng-core`, `genseng-agent-proto`, and `genseng-mcp`:

```bash
cargo test --workspace
```

What is covered:
- URL parsing, navigation isolation, `%PDF-` validation, risky download heuristics, tab layout/reordering, UA token sanitization
- Atomic `0o600` persistence, history deduplication and 5,000-entry cap, settings normalization, offscreen window bounds clamping, tab restoration sanitization
- Origin-only compatibility capture scrubbing (paths/queries/credentials stripped)
- Economy mode `LIVE_BUDGET = 4` protection rules, reopen closed tabs, per-tab HTTPS permission scoping
- Strict MCP tool schema validation, `0o700`/`0o600` UNIX socket creation and live cancellation, `genseng-mcp` JSON-RPC lifecycle errors and tool dispatch

## 2. Two-Process 35-Tab Session Persistence Check

Verifies that saving and restoring a large session (> 24 tabs) across separate OS processes preserves tab order, active selection, bookmarks, pinned tabs, and lazy unloading:

```bash
./scripts/package-mac.sh

TMP_PROFILE="$(mktemp -d)"
python3 - <<'PY' "$TMP_PROFILE"
import json, os, sys
p = sys.argv[1]
tabs = [{"url": f"http://127.0.0.1:9/session/{i}", "title": f"Tab {i}", "pinned": False, "groupId": "default"} for i in range(35)]
with open(os.path.join(p, "browser-state.json"), "w") as f:
    json.dump({"tabs": tabs, "active": 0, "bookmarks": [], "economy": False, "groups": [{"id":"default","name":"Tabs"}], "activeGroup":"default", "sidebarOpen": False}, f)
with open(os.path.join(p, "settings.json"), "w") as f:
    json.dump({"restoreSession": True, "appearance": "system", "searchEngine": "google"}, f)
PY

./dist/Genseng.app/Contents/MacOS/Genseng --genseng-session-check=write --genseng-test-profile="$TMP_PROFILE"
./dist/Genseng.app/Contents/MacOS/Genseng --genseng-session-check=read --genseng-test-profile="$TMP_PROFILE"
rm -rf "$TMP_PROFILE"
```

## 3. Live `WKWebView` & MCP Compatibility Self-Test

Starts an embedded local HTTP + WebSocket fixture server on `127.0.0.1:0`, configures an isolated temporary profile, and executes 26 live browser checks against real `WKWebView` instances and the compiled `genseng-mcp` binary:

```bash
TMP_SELF="$(mktemp -d)"
./dist/Genseng.app/Contents/MacOS/Genseng \
  --genseng-self-test \
  --genseng-profile="$TMP_SELF" \
  --genseng-report="$TMP_SELF/report.json"
rm -rf "$TMP_SELF"
```

### Coverage & Known Scope Boundaries

- **Automated against local fixtures**: Chrome bridge isolation from untrusted pages, `target="_blank"` & `window.close()`, edited-tab prompt stay/leave flow, `POST` form submission, session-cookie popup opener flow, `localStorage`/`IndexedDB`/WebSocket, downloads + Downloads window actions, `createPDFWithConfiguration` `%PDF-` export + inline/local/downloaded PDF viewing, main-frame compatibility capture (`403` / `grpc-status: 7` without leaking query strings), final-tab reset, Agent Workspace cookie isolation + `genseng-mcp` handshake + approval/denial + socket revocation, renderer replacement on permission revocation, and `clearData` cancellation vs. confirmed cleanup.
- **Requires manual macOS verification**: Live hardware camera/microphone TCC prompts, Finder/system-default launch dialogs, default-browser assignment in macOS System Settings, and real-world multi-hour video call battery/memory profiling.
