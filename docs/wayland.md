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
```

## Compositor matrix (`v0.4.0`)

| Compositor | Screen capture | Overlay & tray | Honest boundary |
| --- | --- | --- | --- |
| **KDE Plasma (KWin)** | `org.kde.KWin.ScreenShot2` (`21.24 ms` median on virtual KWin; `spectacle` fallback) | `wlr-layer-shell` Pill/Popover, 6 locales, `StatusNotifierWatcher` tray | Trusted `Confirm` / ACP approval cards refuse (`Unavailable`) without hardware input provenance |
| **Sway (wlroots)** | `grim` | `wlr-layer-shell` HUD, verified live `1.0 <-> 1.5` scale switching | Same hardware-origin boundary on trusted confirmation |
| **GNOME Shell** | `xdg-desktop-portal` ScreenCast (`266.5 ms` median nested) | No `wlr-layer-shell` on GNOME | Overlay unavailable; `doctor` and `self-check` report it explicitly |
| **Hyprland (wlroots)** | `grim` | `wlr-layer-shell` | Nested container test lacked a usable output; real-GPU reports and PRs welcome |

## KDE Plasma registration

Run `deskdive register` once (or `deskdive register --overwrite` to update an existing entry while keeping unrelated keys) so KWin authorizes `ScreenShot2` in `~/.local/share/applications/deskdive.desktop`. `deskdive doctor` checks whether the entry is present without modifying it.

## Optional physical takeover on native Wayland

With a Linux `--features wayland` build, set `DESKDIVE_WAYLAND_MONITOR=1` for the process that should monitor physical input. Check access first:

```sh
DESKDIVE_WAYLAND_MONITOR=1 deskdive doctor --session wayland
DESKDIVE_WAYLAND_MONITOR=1 deskdive mcp --session wayland
```

This is off by default. Linux evdev can see input in **other applications**, including password fields. DeskDive opens event devices read-only and passes on only generic key activity and Escape, pointer motion, buttons and scrolling. It does not record typed text or grab devices. Access to the `input` group grants broad privileges. Use a trusted local account and avoid running DeskDive as root.

`doctor` checks read access. An input remapper that grabs a device exclusively can prevent delivery even when this check passes. DeskDive also listens to Glide virtual pointers for interruption only. Their buttons, motion and scroll can pause work. They cannot supply keys, count as physical hardware or approve actions. Other virtual devices are ignored. Verify takeover with your actual keyboard and pointer before relying on it.

A key press, click, scroll or movement above the controller's deadband can pause running work. Press Escape twice within 350 ms to stop. If a keyboard with Escape or a pointing device is unavailable at startup, observation can continue without monitoring. Restart after correcting permissions. Losing monitoring mid-session pauses work and marks monitoring as failed. Monitoring alone cannot enable input injection or authorize Confirm. The backend advertises no bounded intervention or keyboard confirmation capability.

## Safety boundary on native Wayland

Because current Wayland pointer backends do not expose physical input origin, `Confirm` and ACP permission cards return `Unavailable` on native Wayland (fail-closed). On Wayland desktops that provide XWayland, `--session x11` remains available for full interactive confirmation.

Wayland compositors vary across distributions and GPU drivers. Issues and PRs with `deskdive doctor --json` output are welcome in the issue tracker or the Wayland thread in GitHub Discussions.
