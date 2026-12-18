# Agent Workspace & MCP Server (`genseng-mcp`)

Genseng Browser includes an optional, isolated **Agent Workspace** that exposes five constrained browser automation tools to local Model Context Protocol (MCP) clients via the standalone Rust `genseng-mcp` binary.

## Isolation & Trust Model

When **Tools -> Agent Workspace…** is enabled:

1. Genseng opens a dedicated **"Genseng Agent — close this window to stop"** window backed by `SessionKind::AgentEphemeral` (`WKWebsiteDataStore::nonPersistentDataStore`). Personal cookies, tabs, history, bookmarks, downloads, popups, and media permissions are completely inaccessible to the agent.
2. `AgentSocketServer` binds a private UNIX domain socket inside `std::env::temp_dir()/gsg-<pid>-<seq>/bridge.sock` with `0o700` directory permissions and `0o600` socket permissions.
3. A bridge descriptor (`agent-bridge.json`) is written inside the profile directory with `0o600` permissions, and you can export a ready-to-use `Genseng-MCP.json` config pointing to the sibling `genseng-mcp` binary.
4. Closing the agent window or clicking **Stop Agent Now** increments the session epoch, cancels in-flight socket calls via a shared `AtomicBool`, removes the socket directory, and wipes the ephemeral `WKWebsiteDataStore`.

## MCP Tools

| Tool | Arguments | Approval Required | Notes |
| --- | --- | --- | --- |
| `genseng_snapshot` | `{}` | No (read-only) | Returns page title, URL, visible body text (up to 12,000 chars), frame count, and up to 200 visible interactive elements with single-use `<uuid>:<index>` refs. |
| `genseng_navigate` | `{ "url": string }` | Yes | Allows `http://` and `https://` URLs without embedded credentials (`maxLength: 4096`). |
| `genseng_click` | `{ "ref": string }` | Yes | Validates snapshot signature before click; rejects `<input type="file">` and `<input type="password">`; invalidates refs after mutation. |
| `genseng_fill` | `{ "ref": string, "text": string }` | Yes | Editable non-readonly `INPUT` (`text`, `search`, `url`, `email`, `tel`) and `TEXTAREA` only; rejects `password`, `one-time-code`, `cc-*`, `transaction-*` autocomplete fields. |
| `genseng_scroll` | `{ "pixels": integer }` | Yes | Bounded vertical scroll (`-2000..=2000`); invalidates snapshot refs. |

Every mutating action verifies that the agent window has not navigated away or closed between showing the native confirmation sheet and executing on the main thread.

## Client Configuration Example

Export **Genseng-MCP.json** directly from **Tools -> Agent Workspace…** -> **Export MCP Configuration**, or point any stdio MCP client to `genseng-mcp`:

```json
{
  "mcpServers": {
    "genseng": {
      "command": "/path/to/Genseng.app/Contents/MacOS/genseng-mcp",
      "args": ["/path/to/agent-bridge.json"]
    }
  }
}
```

### Supported Protocol Details

- **JSON-RPC `2.0` over stdio** (max line size: `65,536` bytes)
- **Protocol Versions**: `2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`
- Enforces `initialize` followed by `notifications/initialized` before serving `tools/list` or `tools/call` (returning `-32000` if called early)
- Socket framing limits: `16 KiB` request max, `256 KiB` response max, `90s` server timeout, `95s` client timeout, max `4` concurrent socket clients (single active command lock with busy error if contended)
