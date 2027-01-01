# Host protocol and stdio MCP

DeskDive integrates with coding agents in two directions without altering existing provider keys or subscriptions.

## 1. Host connects to DeskDive (`deskdive connect`)

`deskdive connect <host>` registers DeskDive as a local stdio MCP server (`deskdive mcp`) using atomic file replacement, preserving UTF-8 BOMs, and refusing symlinked or multi-hard-link config files.

| Host ID | Aliases | Default config path | Env override |
| --- | --- | --- | --- |
| `claude-code` | `claude` | `~/.claude.json` | `CLAUDE_CONFIG_DIR` |
| `codex` | | `~/.codex/config.toml` | `CODEX_HOME` |
| `gemini-cli` | | `~/.gemini/settings.json` | |
| `opencode` | `open-code` | `~/.config/opencode/opencode.json` | `XDG_CONFIG_HOME` |
| `cursor` | | `~/.cursor/mcp.json` | |
| `antigravity` | `agy` | `~/.gemini/config/mcp_config.json` | |
| `github-copilot` | `copilot` | `~/.copilot/mcp-config.json` | `COPILOT_HOME` |

Use `--host-config <PATH>` to target an explicit file. Run `deskdive mcp --print-config` to print JSON config without editing files.

## 2. DeskDive launches an installed CLI (`deskdive agent`)

```sh
deskdive agent <cli> [args...]
```

Launches `<cli>` with inherited stdio so the CLI keeps its own auth, flags, transcript format, and permissions. DeskDive exports `DESKDIVE_MCP_ATTACH=1`, `DESKDIVE_MCP_ARGS=mcp --attach-only`, `DESKDIVE_CONFIG`, and `DESKDIVE_IPC_SOCKET` into the child process environment.

## 3. Six stdio MCP tools

- `desktop_observe`: capture frame and/or semantic metadata (`monitor_id`, `include_image`, `roi`, `max_size`, `task_reference`).
- `desktop_act`: execute single actions, semantic intents, or bounded action workflows with `request_id` idempotency.
- `overlay_annotate`: draw click-through visual highlights or labels without moving the pointer.
- `session_status`: report current session phase, display backend, and active holds.
- `session_resume`: read-only status check returning local recovery guidance (`deskdive resume` or HUD) so remote MCP calls cannot bypass physical takeover.
- `session_stop`: halt the session and release held inputs immediately.

Operational logs stay strictly on `stderr`; `stdout` carries MCP JSON-RPC traffic only.
