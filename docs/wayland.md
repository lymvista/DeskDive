# Linux Wayland and X11 Guide

On Linux, DeskDive detects your display server automatically and verifies that it answers, so a Wayland desktop that also exposes XWayland is recognized accurately. Run `deskdive doctor --json` to inspect the active backend and fix commands.

## Wayland is now built into official Linux releases

Starting with `v0.4.0`, both Linux release archives (`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, `GLIBC 2.39` baseline on Ubuntu 24.04) are compiled with `--features wayland`. If building from source, pass the feature flag explicitly:

```sh
cargo install --locked --features wayland --git https://github.com/lymvista/DeskDive
```

## Session selection

In rare ambiguous cases (such as nested compositors), an interactive terminal asks once and remembers your choice. In non-interactive contexts (pipes or `deskdive mcp`), DeskDive follows the declared session automatically.

```sh
deskdive run --session wayland                  # choose explicitly (also: --session x11)
DESKDIVE_SESSION=x11 deskdive run               # override from environment
deskdive run --forget-session                   # clear a remembered choice
deskdive mcp --print-config --session wayland   # keep --session in the printed MCP command
deskdive register                               # KDE Plasma: authorize KWin ScreenShot2 + fake-input
deskdive register --input-beacon                # install the physical input safety beacon (system service)
deskdive register --input-beacon --no-root      # install the beacon as a systemd user service
```

## Compositor matrix (`v0.4.0`)

| Compositor | Screen capture | Overlay & tray | Honest boundary |
| --- | --- | --- | --- |
| **KDE Plasma (KWin)** | `org.kde.KWin.ScreenShot2` (`21.24 ms` median on virtual KWin; `spectacle` fallback) | `wlr-layer-shell` Pill/Popover, 6 locales, `StatusNotifierWatcher` tray | Trusted `Confirm` / ACP approval cards refuse (`Unavailable`) without hardware input provenance |
| **Sway (wlroots)** | `grim` | `wlr-layer-shell` HUD, verified live `1.0 <-> 1.5` scale switching | Same hardware-origin boundary on trusted confirmation |
| **GNOME Shell** | `xdg-desktop-portal` ScreenCast (`266.5 ms` median nested) | No `wlr-layer-shell` on GNOME | Overlay unavailable; `doctor` and `self-check` report it explicitly |
| **Hyprland (wlroots)** | `grim` | `wlr-layer-shell` | Nested container test lacked a usable output; real-GPU reports and PRs welcome |

## KDE Plasma registration and input

Run `deskdive register` once (or `deskdive register --overwrite` to update an existing entry while keeping unrelated keys) so KWin authorizes both `ScreenShot2` and `org_kde_kwin_fake_input` in `~/.local/share/applications/deskdive.desktop`. `deskdive doctor` checks whether the entry is present without modifying it.

- **KDE Plasma input injection**: Pointer moves, clicks, scrolling, key chords and text input use KWin's `org_kde_kwin_fake_input` interface when the desktop entry declares `X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input`. It is disabled by default; set `DESKDIVE_WAYLAND_INPUT=1` to opt in to experimental Wayland input for testing. Never enable it while destructive-action confirmation matters, because synthetic input cannot be distinguished from physical clicks on the HUD yet.
- **Physical input takeover and double-Escape**: Install the optional safety beacon with `deskdive register --input-beacon` (system service via `sudo`; systemd runs it as a dynamic user in the `input` group with no capabilities) or `deskdive register --input-beacon --no-root` (user service using device permissions you already have or arranged out of band). The beacon watches physical `evdev` devices and publishes only FREE/BUSY state and physical Escape presses (for the double-Escape emergency stop); it never exposes other keycodes or pointer coordinates. `deskdive doctor` reports beacon health and device access.

## Safety boundary on native Wayland

Because current Wayland pointer backends do not expose physical input origin, `Confirm` and ACP permission cards return `Unavailable` on native Wayland (fail-closed). The input beacon can pause an active run and report double-Escape, but it does not provide per-event hardware provenance for synthetic versus physical HUD clicks. On Wayland desktops that provide XWayland, `--session x11` remains available for full interactive confirmation.

Wayland compositors vary across distributions and GPU drivers. Issues and PRs with `deskdive doctor --json` output are welcome in the issue tracker or the Wayland thread in GitHub Discussions.
