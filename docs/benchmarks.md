# Benchmarks and binary footprint

Every official stripped release binary stays under the `25 MiB` (`26,214,400 B`) ceiling with `lto = "fat"`, `codegen-units = 1`, `opt-level = "s"`, `strip = "symbols"`, and `trim-paths = "all"`.

## `v0.6.0-rc1` official release binary sizes

All five official binaries were built on GitHub Actions run `53119605799` at commit `02b6e21` and verified against `SHA256SUMS` (`522 B`, `0` host-path string leaks).

| Target | Triple | Unpacked | Archive | Headroom vs 25 MiB | Source |
| --- | --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `12,323,760 B` (`11.75 MiB`) | `5,882,873 B` (`5.61 MiB`) | `13.25 MiB` | GitHub Actions run `53119605799` (`02b6e21`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| macOS Intel | `x86_64-apple-darwin` | `13,934,680 B` (`13.29 MiB`) | `6,437,859 B` (`6.14 MiB`) | `11.71 MiB` | GitHub Actions run `53119605799` (`02b6e21`, `MACOSX_DEPLOYMENT_TARGET=14.2`, unsigned) |
| Windows x64 | `x86_64-pc-windows-msvc` | `16,297,984 B` (`15.54 MiB`) | `6,870,078 B` (`6.55 MiB`) | `9.46 MiB` | GitHub Actions run `53119605799` (`02b6e21`, PE `0.6.0.0`, unsigned) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `17,736,152 B` (`16.91 MiB`) | `8,300,312 B` (`7.92 MiB`) | `8.09 MiB` | GitHub Actions run `53119605799` (`02b6e21`, X11 + Wayland) |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `20,386,696 B` (`19.44 MiB`) | `8,915,596 B` (`8.50 MiB`) | `5.56 MiB` | GitHub Actions run `53119605799` (`02b6e21`, X11 + Wayland) |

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
