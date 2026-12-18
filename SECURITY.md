# Security Policy

Genseng Browser enforces process, origin, storage, and capability isolation between the native macOS UI, untrusted web pages, local file viewers, and optional Model Context Protocol (MCP) automation.

## Security Boundaries

| Boundary | Enforcement Mechanism |
| --- | --- |
| Website JavaScript isolation | Regular browsing tabs use `register_chrome_bridge = false` (`window.webkit.messageHandlers.genseng` is not registered on normal tabs). Only internal `Chrome` and `Downloads` windows register the control bridge. |
| Internal UI assets | `genseng-ui://chrome/*` is served from compiled static assets in `genseng-app` with strict CSP rules (`script-src 'none'` on `home.html` and `agent-home.html`). |
| Local HTML documents | Opened only inside dedicated windows configured with `SessionKind::IsolatedNoJs` (`setAllowsContentJavaScript(false)`) and ephemeral storage. |
| Local PDF allowlist | Local `file://` PDFs require explicit allowlisting via `PdfAllowlist::authorize` (`%PDF-` header magic check + canonical extension validation). Arbitrary cross-file `file://` navigation is blocked. |
| Site permissions & revocation | Camera, microphone, and location grants are scoped to `(tab_id, top_https_origin, requester_https_origin)`. Revoking permissions replaces the tab's `WKWebView` instance (`revoke_media_capture()` + renderer swap). |
| Agent Workspace & MCP | Opt-in only; runs inside a separate non-persistent `WKWebsiteDataStore` with no personal cookies, popups, downloads, or media permissions. Mutating actions (`navigate`, `click`, `fill`, `scroll`) require explicit native `NSAlert` approval and verify page URL stability before execution. |
| Local IPC socket | The Agent UNIX domain socket uses a `0o700` temporary directory (`gsg-<pid>-<seq>/bridge.sock`) with `0o600` socket permissions, 16 KiB max request size, 256 KiB max response size, and single active request concurrency. |
| Profile persistence | Settings, history, session state, downloads, and compatibility captures are written atomically with `0o600` file permissions. |

## Reporting a Vulnerability

Please **do not open public GitHub issues** for suspected security vulnerabilities.

Instead, report vulnerabilities privately through **GitHub Security Advisories** (`Security` tab -> `Report a vulnerability` in this repository) with:

- Affected crate, file, or component
- Reproduction steps or proof of concept
- Expected vs. actual security boundary behavior
- macOS version and CPU architecture (`arm64` or `x86_64`)

Confirmed security fixes will be released promptly once verified against the automated self-test suite.
