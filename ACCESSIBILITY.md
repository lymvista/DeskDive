# Accessibility Statement

DeskDive aims to stay usable across keyboard-only terminals, assistive setups, and multiple display scales. This document summarizes what is currently supported, known limitations, and how to report barriers.

## Keyboard navigation, CLI alternatives, and stopping

- Every core workflow runs from the CLI with plain text or machine-readable `--json` output (`deskdive self-check --json`, `deskdive doctor --json`, `deskdive connect <host>`, `deskdive agent <cli>`, `deskdive run`, `deskdive plan`, `deskdive guide`, `deskdive stop`).
- Structured logs never write to stdout, so `deskdive mcp` JSON-RPC streams and `--json` CLI outputs stay clean for scripts and screen readers.
- When the floating HUD is enabled (`--hud`), you can configure its anchor (`--hud-anchor`: `top-right`, `top-left`, `bottom-right`, `bottom-left`), style (`--hud-style`: `pill`, `compact`, `minimal`), target display (`--hud-monitor`), scale (`--hud-scale`), and top offset (`--hud-top-offset`).
- Stopping never depends on clicking a small HUD target: move the physical mouse, press a physical key where native input monitoring is active, or run `deskdive stop` (or MCP `session_stop`).

## Languages, contrast, and text rendering

- Documentation and the website are available in 9 languages: English (`en`), Simplified Chinese (`zh-CN`), German (`de`), Japanese (`ja`), Korean (`ko`), Spanish (`es`), Brazilian Portuguese (`pt-BR`), Russian (`ru`), and Turkish (`tr`).
- Pass `--locale <tag>` (for example `en-US` or `zh-CN`) for preferred operator/UI locale selection.
- The floating HUD renders with `tiny-skia` and `cosmic-text` using configurable scale (`[ui] hud_scale` or `--hud-scale`) to remain legible on HiDPI and scaled displays.

## Known limitations

- On Linux Wayland, floating HUD placement depends on compositor capabilities; GNOME does not expose `wlr-layer-shell` overlay positioning.
- DeskDive does not bundle a screen reader or standalone text-to-speech synthesizer.
- On Windows, `overlay_annotate` labels are currently visual-only. DeskDive does not expose them as a screen-reader live region or announce them automatically to NVDA. Ask your connected coding agent or assistant to include equivalent hints in its text reply. [Issue #255](https://github.com/lymvista/DeskDive/issues/255) remains open for future opt-in accessibility work.
- Live hardware verification of floating HUD announcements and IME focus behavior is still ongoing across macOS and Windows.

## Reporting accessibility barriers

If you encounter a keyboard trap, unreadable contrast, broken scaling, missing localized text, or screen-reader obstacle, open an issue in the repository issue tracker with:

1. Operating system, desktop session or terminal emulator, and display scale.
2. Active locale (`--locale`) and HUD flags used (if any).
3. Steps to reproduce and `deskdive doctor --json` output (redacting any private paths or identifiers).
