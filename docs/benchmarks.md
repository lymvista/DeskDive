# Benchmarks and binary footprint

Every official stripped release binary stays under the `25 MiB` (`26,214,400 B`) ceiling with `lto = "fat"`, `codegen-units = 1`, `opt-level = "s"`, `strip = "symbols"`, and `trim-paths = "all"`.

## `v0.6.0-rc1` pre-tag measured binary sizes

| Target | Triple | Unpacked | Archive | Source |
| --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `12,307,216 B` (`11.74 MiB`) | `5,877,760 B` (`5.61 MiB`) | Native M4 build (`MACOSX_DEPLOYMENT_TARGET=14.2`, `01d0731`) |
| macOS Intel | `x86_64-apple-darwin` | `13,930,544 B` (`13.29 MiB`) | `6,440,960 B` (`6.14 MiB`) | Cross-build on M4 (`MACOSX_DEPLOYMENT_TARGET=14.2`, `01d0731`) |
| Windows x64 (GNU ref) | `x86_64-pc-windows-gnu` | `14,181,376 B` (`13.52 MiB`) | `6,340,561 B` (`6.05 MiB`) | Local MinGW reference (`0177c77`); official release ships MSVC from CI |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `20,414,984 B` (`19.47 MiB`) | `8,849,818 B` (`8.44 MiB`) | Local X11 + Wayland unified build (`0177c77`, `5.53 MiB` headroom) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | Built on CI | Built on CI | GitHub Actions `ubuntu-24.04-arm` |

Final CI release bytes and build provenance update automatically after `v0.6.0-rc1` assets publish.

## Codebase comparison (`v0.5.2` vs `v0.6.0-rc1`)

| Tree | `v0.5.2` | `v0.6.0-rc1` |
| --- | --- | --- |
| Production code | `208,447` Rust (`303` files) + `3,926` `engine/` | `26,065` Rust (`47` files, `4` crates) |
| Public tests | `108,200` | `8,357` (`tests/blackbox/`, `41` active, `2` ignored) |
| In-crate unit tests | Inline in `src/` | `0` (enforced by `repo_hygiene`) |
| Total public lines | `320,573` | `34,422` |

## Real-environment verification summary

- **Linux X11**: capture, input, floating HUD, `deskdive stop` (`< 1s`), and MCP workflow tests passing.
- **Linux Wayland**: unified binary tested on KDE, GNOME, and Hyprland Portal/PipeWire environments (workflow actions refuse honestly when compositor support is unavailable).
- **macOS (Apple M4)**: ScreenCaptureKit, Accessibility, Vision, native arm64 & Intel cross builds verified (`0` `/Users/` string leaks).
- **Windows 10 KVM**: WGC capture, UIA semantics, WASAPI audio, and clean MinGW cross build (`0` `.drectve` warnings, `0` `/home/lym` string leaks).
- **Live model protocols**: Gemini Live full-duplex WebSocket, local MiniCPM-o 5.5 WebSocket, local Qwen4 HTTP, and DeepSeek HTTP verified.
