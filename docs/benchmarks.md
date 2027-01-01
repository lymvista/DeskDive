# Benchmarks and binary footprint

Every official stripped release binary stays under the `25 MiB` (`26,214,400 B`) ceiling with `lto = "fat"`, `codegen-units = 1`, `opt-level = "s"`, `strip = "symbols"`, and `trim-paths = "all"`.

## `v0.6.0-rc2` official release binary sizes

All five official binaries were built on GitHub Actions run `53148083563` at commit `cf25731` and verified against `SHA256SUMS` (`522 B`).

| Target | Triple | Unpacked | Archive | Headroom vs 25 MiB | Source |
| --- | --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `12,440,144 B` (`11.86 MiB`) | `5,941,204 B` (`5.67 MiB`) | `13.14 MiB` | GitHub Actions run `53148083563` (`cf25731`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| macOS Intel | `x86_64-apple-darwin` | `14,062,680 B` (`13.41 MiB`) | `6,505,220 B` (`6.20 MiB`) | `11.59 MiB` | GitHub Actions run `53148083563` (`cf25731`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| Windows x64 | `x86_64-pc-windows-msvc` | `16,467,456 B` (`15.70 MiB`) | `6,939,601 B` (`6.62 MiB`) | `9.30 MiB` | GitHub Actions run `53148083563` (`cf25731`, PE `0.6.0.0`, unsigned) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `17,932,760 B` (`17.10 MiB`) | `8,377,365 B` (`7.99 MiB`) | `7.90 MiB` | GitHub Actions run `53148083563` (`cf25731`, X11 + Wayland) |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `20,550,792 B` (`19.60 MiB`) | `8,988,257 B` (`8.57 MiB`) | `5.40 MiB` | GitHub Actions run `53148083563` (`cf25731`, X11 + Wayland) |

## Codebase comparison (`v0.5.2` vs `v0.6.0-rc2`)

| Tree | `v0.5.2` | `v0.6.0-rc2` |
| --- | --- | --- |
| Production code | `208,447` Rust (`303` files) + `3,926` `engine/` | `28,371` Rust (`47` files, `4` crates) |
| Public tests | `108,200` | `8,632` (`tests/blackbox/`, `43` active, `2` ignored) |
| In-crate unit tests | Inline in `src/` | `0` (enforced by `repo_hygiene`) |
| Total public lines | `320,573` | `37,003` |

## Real-environment verification summary

- **Linux X11**: capture, input, floating HUD, idle-safe MCP, `deskdive stop` and `deskdive resume`, and double-Escape stop verified.
- **Linux Wayland**: unified binary verified on headless GNOME 46 / Mutter 46.2 (`1920x1080`) with persistent `0600` restore tokens, PipeWire `SPA_TYPE_Choice` format negotiation, and non-blocking MCP dispatch.
- **macOS (Apple Silicon)**: Retina scaling, `Calculator.app` US-ANSI keycodes and shifted chords (`#440`, `#441`, `#451`), and `CGEventTap` deadband verified.
- **Windows 10 VM**: `PER_MONITOR_AWARE_V2` DPI (`1920x1080`), GDI capture fallback, fail-closed missing-monitor handling, LL takeover hooks, and named-pipe stop verified (hardware GPU WGC remains unverified on VM).
- **Diagnostics**: `deskdive doctor --auth` bounded HTTP `401`/`200` endpoint probing and secret redaction verified (`#452`).
