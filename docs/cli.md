# CLI reference

DeskDive exposes 12 subcommands from a single native Rust binary.

## Global flags

- `--json`: emit machine-readable JSON on `stdout`.
- `--log <SPEC>`: tracing filter specification (for example `deskdive=info`).
- `--log-format <text|jsonl>`: log format written to `stderr` or `--log-file`.
- `--log-file <PATH>`: rolling log file path (logs are never written to `stdout`).
- `--locale <TAG>`: preferred locale tag (for example `en-US`, `zh-CN`, `tr`).
- `--config <TOML>`: path to `deskdive.toml` (`version = 3`).
- `--hud`, `--hud-anchor`, `--hud-style`, `--hud-monitor`, `--hud-scale`, `--hud-top-offset`, `--skin`: floating status HUD options in graphical sessions.
- `--session <wayland|x11>`: explicit Linux display backend override.
- `--forget-session`: clear persisted Linux display backend preference before starting.

## Subcommands

| Command | Purpose |
| --- | --- |
| `deskdive run [PROMPT]` | Run a desktop control task against configured model routes (`--task`, `--task-kind`, `--codec <json|xml>`, `--max-turns`, `--dev`, `--observation-json`). |
| `deskdive plan [PROMPT]` | Observe and plan without injecting synthetic input. |
| `deskdive guide [PROMPT]` | Render guidance overlays without injecting synthetic input. |
| `deskdive agent <CLI> [ARGS...]` | Launch an installed coding agent CLI with inherited stdio and stdio MCP attachment. |
| `deskdive mcp` | Serve the 6 DeskDive desktop tools over stdio MCP (`--attach-only`, `--print-config`, `--observation-json`). Bare non-TTY `deskdive` falls back to `deskdive mcp` with a stderr warning for older host configs; explicit `["mcp"]` is recommended. |
| `deskdive connect <HOST>` | Register DeskDive stdio MCP in a host config (`claude-code`, `codex`, `gemini-cli`, `opencode`, `cursor`, `antigravity`, `github-copilot`; `--host-config <PATH>`). |
| `deskdive disconnect <HOST>` | Remove DeskDive's managed stdio MCP entry from a host config. |
| `deskdive stop` | Stop an active session over local IPC and release held inputs. |
| `deskdive resume` | Locally rearm a paused DeskDive session over local IPC. |
| `deskdive doctor [--auth]` | Inspect config, credentials, display, audio, accessibility, and system `ffmpeg` (`--auth` runs bounded HTTP/WebSocket endpoint probes without printing secrets). |
| `deskdive self-check` | Run offline local capture, overlay, and input-release self-check. |
| `deskdive record` | Record desktop frames to MP4 via system `ffmpeg` (`-o`, `--duration-secs`, `--fps`, `--observation-json`). |

Run `deskdive <subcommand> --help` for full flags.
