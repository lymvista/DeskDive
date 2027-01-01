# Benchmarks and binary footprint

Every official stripped release binary stays under the `25 MiB` (`26,214,400 B`) ceiling with `lto = "fat"`, `codegen-units = 1`, `opt-level = "s"`, `strip = "symbols"`, and `trim-paths = "all"`.

## `v0.6.0-rc3` official release binary sizes

All five official binaries were built on GitHub Actions run `53183943303` (attempt 2) at commit `3b8f7a8` and verified against `SHA256SUMS` (`522 B`).

| Target | Triple | Unpacked | Archive | Headroom vs 25 MiB | Source |
| --- | --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `12,490,224 B` (`11.91 MiB`) | `5,966,513 B` (`5.69 MiB`) | `13.09 MiB` | GitHub Actions run `53183943303` (`3b8f7a8`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| macOS Intel | `x86_64-apple-darwin` | `14,124,752 B` (`13.47 MiB`) | `6,533,549 B` (`6.23 MiB`) | `11.53 MiB` | GitHub Actions run `53183943303` (`3b8f7a8`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| Windows x64 | `x86_64-pc-windows-msvc` | `16,568,832 B` (`15.80 MiB`) | `6,974,109 B` (`6.65 MiB`) | `9.20 MiB` | GitHub Actions run `53183943303` (`3b8f7a8`, PE `0.6.0.0`, unsigned) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `17,670,360 B` (`16.85 MiB`) | `8,273,376 B` (`7.89 MiB`) | `8.15 MiB` | GitHub Actions run `53183943303` (`3b8f7a8`, X11 + Wayland) |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `20,285,192 B` (`19.35 MiB`) | `8,884,856 B` (`8.47 MiB`) | `5.65 MiB` | GitHub Actions run `53183943303` (`3b8f7a8`, X11 + Wayland) |

## Codebase comparison (`v0.5.2` vs `v0.6.0-rc3`)

| Tree | `v0.5.2` | `v0.6.0-rc3` |
| --- | --- | --- |
| Production code | `208,447` Rust (`303` files) + `3,926` `engine/` | `30,441` Rust (`47` files, `4` crates) |
| Public tests | `108,200` | `8,781` (`tests/blackbox/`, `44` active, `2` ignored) |
| In-crate unit tests | Inline in `src/` | `0` (enforced by `repo_hygiene`) |
| Total public lines | `320,573` | `39,222` |

## Real-environment verification summary

- **Linux X11**: capture, input, floating click-through HUD annotations (`#459`), idle-safe MCP, `deskdive stop` and `deskdive resume`, and double-Escape stop verified.
- **Linux Wayland**: unified binary with persistent `0600` restore tokens (saved only on full pointer and keyboard consent, stale capture-only tokens cleared automatically), bounded Mutter D-Bus probe, PipeWire `SPA_TYPE_Choice` format negotiation, non-blocking MCP dispatch, and Latin-1/Euro/oe/OE keysyms verified (`#448`, `#460`). Native Wayland HUD rendering remains an experimental preview.
- **macOS (Apple Silicon)**: Retina scaling, `Calculator.app` US-ANSI keycodes and shifted chords (`#440`, `#441`, `#451`), and `CGEventTap` deadband verified.
- **Windows 10 VM**: `PER_MONITOR_AWARE_V2` DPI (`1920x1080`), GDI capture fallback, fail-closed missing-monitor handling, LL takeover hooks, named-pipe stop, visible click-through HUD annotations with taskbar hiding and capture exclusion (`#459`), and node-target resolution without a prior image (`#455`) verified (hardware GPU WGC remains unverified on VM).
- **Diagnostics and CLI**: `deskdive doctor --auth` bounded HTTP `401`/`200` endpoint probing and secret redaction verified (`#452`); bare non-TTY `deskdive` serves MCP stdio (`#456`).
