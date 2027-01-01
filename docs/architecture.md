# Architecture

DeskDive is organized as four focused Rust crates compiled into one stripped binary under `25 MiB`:

| Crate | Responsibility |
| --- | --- |
| `crates/deskdive-core` | Pure domain core: session ownership, cancellation, timeline/memory contracts, routing topology types, and port traits. Zero OS, network, or vendor SDK dependencies. |
| `crates/deskdive-platform` | Native OS backends for Linux (X11 and Wayland in one binary), macOS (ScreenCaptureKit, Accessibility, Vision), and Windows (WGC, UIA, WASAPI), plus real-time audio DSP (`aec3`, `rubato`, `earshot`, `ringbuf`) and image resizing/encoding. |
| `crates/deskdive-adapters` | Model wire adapters (full-duplex WebSocket and turn-based HTTP), tool codecs (JSON and XML), SQLite memory store, 6-tool stdio MCP server (`rmcp`), local IPC (`interprocess`), config (`figment`), secrets (`keyring`), host `connect`/`disconnect`, and `ffmpeg-sidecar` recording. |
| `crates/deskdive` | Binary entrypoint, CLI (`clap`), runtime wiring, and click-through floating HUD (`winit`, `tiny-skia`, `cosmic-text`, `tray-icon`). |

## Key boundaries

- **Single local owner**: One session owner coordinates input admission, active holds, cancellation, and post-action observations. Physical mouse or keyboard input or `deskdive stop` revokes active authority and releases held keys immediately.
- **Explicit boundaries over popup nagging**: The legacy local confirmation dialog is removed. Users declare private apps, blocked apps, and blocked screen regions explicitly under `[boundaries]` in `deskdive.toml`.
- **Protocol-only model layer**: DeskDive connects straight to standard WebSocket and HTTP endpoints. Local inference servers and browser runtimes stay outside DeskDive.
- **External black-box tests**: Production crates contain zero in-crate `#[test]` or `#[cfg(test)]` modules. Public tests live in `tests/blackbox/` and exercise the compiled `deskdive` binary end to end against local pure-`std` HTTP/WebSocket fixtures, MCP stdio pipes, and repository hygiene scanners.

See [benchmarks.md](benchmarks.md) for current binary sizes and verification details.
