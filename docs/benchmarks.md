# Benchmarks and binary footprint

Every official stripped release binary stays under the `25 MiB` (`26,214,400 B`) ceiling with `lto = "fat"`, `codegen-units = 1`, `opt-level = "s"`, `strip = "symbols"`, and `trim-paths = "all"`.

## `v0.6.0-rc4` official release binary sizes

All five official binaries were built on GitHub Actions run `53327119580` at commit `dc1df10` and verified against `SHA256SUMS` (`522 B`).

| Target | Triple | Unpacked | Archive | Headroom vs 25 MiB | Source |
| --- | --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `12,623,072 B` (`12.04 MiB`) | `6,041,659 B` (`5.76 MiB`) | `12.96 MiB` | GitHub Actions run `53327119580` (`dc1df10`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| macOS Intel | `x86_64-apple-darwin` | `14,256,760 B` (`13.60 MiB`) | `6,609,370 B` (`6.30 MiB`) | `11.40 MiB` | GitHub Actions run `53327119580` (`dc1df10`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| Windows x64 | `x86_64-pc-windows-msvc` | `16,697,344 B` (`15.92 MiB`) | `7,051,773 B` (`6.73 MiB`) | `9.08 MiB` | GitHub Actions run `53327119580` (`dc1df10`, PE `0.6.0.0`, unsigned) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `17,801,688 B` (`16.98 MiB`) | `8,356,811 B` (`7.97 MiB`) | `8.02 MiB` | GitHub Actions run `53327119580` (`dc1df10`, X11 + Wayland) |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `20,437,512 B` (`19.49 MiB`) | `8,977,017 B` (`8.56 MiB`) | `5.51 MiB` | GitHub Actions run `53327119580` (`dc1df10`, X11 + Wayland) |

## Codebase comparison (`v0.5.2` vs `v0.6.0-rc4`)

| Tree | `v0.5.2` | `v0.6.0-rc4` |
| --- | --- | --- |
| Production code | `208,447` Rust (`303` files) + `3,926` `engine/` | `31,402` Rust (`57` files, `4` crates) |
| Public tests | `108,200` | `3,196` (`tests/blackbox/`, `56` active, `0` ignored) |
| In-crate unit tests | Inline in `src/` | `0` (enforced by CI) |
| Total public lines | `320,573` | `34,598` |

## Real-environment verification summary

- **Linux X11**: capture, input, floating click-through HUD annotations (`#459`), overlay exclusion during recording, idle-safe MCP, `deskdive stop` and `deskdive resume`, double-Escape stop, unmapped key refusal (`PR #471`), and screen-edge crop clipping (`PR #472`) verified.
- **Linux Wayland**: unified binary with persistent `0600` restore tokens (saved only on full pointer and keyboard consent, stale capture-only tokens cleared automatically), bounded Mutter D-Bus probe, PipeWire `SPA_TYPE_Choice` format negotiation, localized portal fallback (`#475`, `PR #476`), hot-plug input takeover monitoring (`PR #464`), and Latin-1/Euro/oe/OE keysyms verified (`#448`, `#460`). Native Wayland HUD rendering remains an experimental preview.
- **macOS (Apple Silicon)**: Retina scaling, `Calculator.app` US-ANSI keycodes and shifted chords (`#440`, `#441`, `#451`), and `CGEventTap` deadband verified.
- **Windows 10 VM**: `PER_MONITOR_AWARE_V2` DPI (`1920x1080`), GDI capture fallback, fail-closed missing-monitor handling, 32-bit-safe `SendInput` takeover tagging (`#465`, `#478`, `PR #466`), capture border release when idle/paused/stopped (`#479`), consistent active-window tracking and clearer `private_apps` errors (`#468`, `#480`, `PR #473`), real semantic actions (`#481`), named-pipe stop retry, visible click-through HUD annotations (`#459`), and node-target resolution without a prior image (`#455`) verified (hardware GPU WGC remains pending broader field testing).
- **Diagnostics, streaming, and CLI**: `deskdive doctor --auth` bounded HTTP `401`/`200` endpoint probing and secret redaction (`#452`), bare non-TTY `deskdive` serving MCP stdio (`#456`), integer coordinate `1` mapping (`PR #470`), and streaming Chat Completions premature EOF errors (`PR #474`) verified.
