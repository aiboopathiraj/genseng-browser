# Contributing to Genseng Browser

Thank you for contributing to Genseng Browser! This guide covers local setup, codebase layout, architectural guardrails, and how to test changes before opening a pull request.

## Prerequisites

- **macOS 12.0+** (Monterey or newer; Xcode Command Line Tools installed for `WebKit` and `AppKit` frameworks plus `iconutil` and `sips`)
- **Rust toolchain** supporting **Rust 2024 edition** (`rustup update stable`)
- **Python 3** (standard library only, used by `scripts/generate-icon.py` during `.app` packaging)

## Getting Started

```bash
git clone https://github.com/aiboopathiraj/genseng-browser.git
cd genseng-browser

# Verify compilation and run pure-Rust unit/protocol tests
cargo test --workspace

# Run the browser directly via Cargo
cargo run -p genseng-app

# Or build a signed macOS app bundle at dist/Genseng.app
./scripts/package-mac.sh
```

To use an isolated data directory while developing without touching your normal profile:

```bash
./dist/Genseng.app/Contents/MacOS/Genseng --genseng-profile=/tmp/genseng-dev
```

## Workspace Structure

```
crates/
├── genseng-policy       # URL validation, PDF allowlisting, risky downloads, tab layout rules
├── genseng-state        # Atomic 0o600 persistence, settings, history, bounds clamping
├── genseng-capture      # Origin-only privacy-safe diagnostic ring buffer
├── genseng-core         # Tab/workspace model, Economy mode, downloads & permission state
├── genseng-agent-proto  # MCP tool schemas, isolated DOM script, 0o700/0o600 UNIX socket IPC
├── genseng-mcp          # Standalone stdio MCP server binary (`genseng-mcp`)
├── genseng-engine       # objc2-web-kit / objc2-app-kit safe wrappers & delegates
└── genseng-app          # Native macOS AppKit UI host, menus, dialogs, assets, self-test runner
```

See [docs/architecture.md](docs/architecture.md) for detailed design invariants across crates.

## Coding Guidelines

1. **Preserve strict WebKit & `RefCell` isolation**:
   - Never register `register_chrome_bridge = true` on untrusted website tabs.
   - Never hold `state.borrow()` or `state.borrow_mut()` across AppKit window calls, `WKWebView` load/eval calls, or modal `NSAlert` prompts; extract lightweight `Retained<_>` clones first.
2. **Keep policy logic testable without Cocoa**:
   - Pure policy, state persistence, capture scrubbing, and workspace rules belong in `genseng-policy`, `genseng-state`, `genseng-capture`, `genseng-core`, or `genseng-agent-proto` with `cargo test` unit coverage.
3. **Zero compiler warnings**:
   - All workspace crates should compile cleanly under `cargo check --workspace` and `cargo test --workspace` with no new warnings.
4. **No Electron/Node or third-party C/JS bundle runtimes**:
   - Internal UI stays lightweight static HTML/CSS/vanilla JS embedded cleanly in `crates/genseng-app/assets/` and served via `genseng-ui://`.

## Running Checks Before a PR

Run all three test tiers documented in [docs/testing.md](docs/testing.md):

1. `cargo test --workspace`
2. `./scripts/package-mac.sh`
3. `--genseng-session-check=write` + `--genseng-session-check=read` and `--genseng-self-test` against `dist/Genseng.app` (clean temporary profiles)

## Pull Request Process

- Keep pull requests focused on a single bug fix or feature.
- Update relevant Markdown docs (`README.md`, `docs/`) when adding flags, MCP tools, or architectural changes.
- Report exact tests run and environment (`macOS` version and `arm64`/`x86_64`) in your PR description.
