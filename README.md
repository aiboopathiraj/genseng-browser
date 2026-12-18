# Genseng Browser

A lightweight, native macOS web browser built in **Rust**, **AppKit** (`objc2-app-kit`), and system **`WKWebView`** (`objc2-web-kit`), featuring process/origin isolation, memory-conscious tab unloading, verified local PDF viewing, and an isolated **Agent Workspace** paired with a standalone native MCP server (`genseng-mcp`).

## Why Genseng?

Most desktop web wrappers bundle an entire browser engine and JavaScript runtime (~300+ MB per app). Genseng pairs Rust memory safety and pure-Rust policy/state crates directly with macOS's built-in `WebKit.framework` and `AppKit`:

- **Compact native bundle**: `dist/Genseng.app` builds to ~7.2 MB (`4.2 MB` main binary + `2.7 MB` `genseng-mcp`), dynamically linking only Apple system frameworks (`AppKit`, `WebKit`, `Foundation`, `CoreFoundation`, `CoreServices`).
- **Privacy & isolation by default**: Untrusted website tabs never expose `window.webkit.messageHandlers.genseng`. Local HTML opens inside a separate JavaScript-disabled ephemeral viewer, and local PDFs require explicit `%PDF-` magic-header allowlisting.
- **Economy Mode (`LIVE_BUDGET = 4`)**: Unloads idle background tabs while automatically protecting active, pinned, unsaved-edited, media-active, download-active, and protected web app hosts.
- **Opt-in Agent Workspace + MCP**: Exposes five guarded browser tools (`genseng_snapshot`, `genseng_navigate`, `genseng_click`, `genseng_fill`, `genseng_scroll`) inside a separate ephemeral session with explicit native approval prompts for every mutation.
- **Zero Node.js runtime**: `genseng-mcp` compiles to a single standalone Rust stdio MCP binary inside `Genseng.app/Contents/MacOS/genseng-mcp`.

## Architecture

Genseng is organized into eight Rust workspace crates:

| Crate | Purpose |
| --- | --- |
| `genseng-policy` | URL validation, navigation targets, `%PDF-` header allowlist, risky download checks, tab layout |
| `genseng-state` | Atomic `0o600` persistence (`settings`, `history`, `downloads`, window bounds clamping, crash log) |
| `genseng-capture` | Privacy-preserving diagnostic capture (`300`-entry / `2 min` ring buffer, origin-only scrubbing) |
| `genseng-core` | Multi-tab workspace state machine, Economy mode, downloads state, permission grants, quit guard |
| `genseng-agent-proto` | MCP schema validation, isolated `WKContentWorld` DOM automation script, `0o700`/`0o600` UNIX socket server |
| `genseng-mcp` | Standalone stdio JSON-RPC `2.0` MCP server binary |
| `genseng-engine` | `WKWebView` / `WKDownload` / `WKURLSchemeHandler` (`genseng-ui://`) / `WKScriptMessageHandlerWithReply` bindings |
| `genseng-app` | macOS AppKit windows, menus, embedded HTML/CSS/JS chrome, Agent Workspace UI, CLI self-tests |

For full design details, read [docs/architecture.md](docs/architecture.md).

## Quick Start

### Requirements

- **macOS 12.0+** (`aarch64` Apple Silicon or `x86_64` Intel)
- **Xcode Command Line Tools**
- **Rust toolchain** (2024 edition)
- **Python 3** (standard library only, for icon generation during bundling)

### Build, Test & Package

```bash
git clone https://github.com/aiboopathiraj/genseng-browser.git
cd genseng-browser

# Run pure-Rust unit and MCP protocol tests
cargo test --workspace

# Run directly from Cargo
cargo run -p genseng-app

# Build and sign dist/Genseng.app
./scripts/package-mac.sh

# Or build a drag-to-Applications .dmg disk image in dist/
./scripts/package-dmg.sh
```

You can also download packaged `.dmg` builds (when published) from [GitHub Releases](https://github.com/aiboopathiraj/genseng-browser/releases). Note that `.dmg` and `.app` binaries in `dist/` are excluded from Git source tracking; `scripts/package-dmg.sh` reproduces the `.dmg` locally.

Launch the packaged browser with a custom or isolated profile:

```bash
./dist/Genseng.app/Contents/MacOS/Genseng --genseng-profile=/tmp/genseng-profile
```

## Using the Agent Workspace (`genseng-mcp`)

1. Open **Tools -> Agent Workspace…** and confirm enabling the temporary session.
2. Export **Genseng-MCP.json** (or configure your MCP client manually using the exported `agent-bridge.json` descriptor):

```json
{
  "mcpServers": {
    "genseng": {
      "command": "/Applications/Genseng.app/Contents/MacOS/genseng-mcp",
      "args": ["~/Library/Application Support/Genseng/agent-bridge.json"]
    }
  }
}
```

See [docs/agent-mcp.md](docs/agent-mcp.md) for the complete protocol, security guarantees, and tool schemas.

## Verification

Genseng includes three verification layers documented in [docs/testing.md](docs/testing.md):

1. **Workspace unit & IPC tests**: `cargo test --workspace` (20 tests)
2. **Two-process 35-tab session persistence**: `--genseng-session-check=write` & `read`
3. **Live `WKWebView` & `genseng-mcp` compatibility suite**: `--genseng-self-test` (26 end-to-end checks against a synthetic local HTTP/WebSocket fixture server)

## Documentation

- [Architecture Guide](docs/architecture.md)
- [Agent Workspace & MCP Protocol](docs/agent-mcp.md)
- [Testing Guide](docs/testing.md)
- [Contributing Guide](CONTRIBUTING.md)
- [Security Policy](SECURITY.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)

## License

Licensed under the [MIT License](LICENSE).
