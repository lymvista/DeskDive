# Linux X11 and Wayland guide

One Linux release binary (`x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`, built on Ubuntu 24.04 / `GLIBC 2.39`) supports both X11 and Wayland sessions. No separate feature flag is required when installing or building from source.

## Install and verify

```sh
curl -fsSL https://deskdive.dev/install.sh | sh
deskdive self-check
deskdive doctor --json
```

## Display session selection

DeskDive detects X11 or Wayland automatically. Override or reset with global flags:

```sh
deskdive --session x11 doctor --json
deskdive --session wayland doctor --json
deskdive --forget-session doctor --json
```

## Building from source on Linux

Install native development headers before running `cargo build --release --locked --bin deskdive`:

```sh
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libpulse-dev libclang-dev
```

## Backends used

- **X11**: `x11rb` (`MIT-SHM`, `XTest`, `XInput2`, `RandR`, `XFixes`).
- **Wayland**: `ashpd` (`ScreenCast` + `RemoteDesktop` portals), `pipewire-sys`/`libspa-sys`, `evdev`, `atspi`.
- **Audio**: `cpal` + `aec3` + `rubato` + `earshot`.

When a Wayland compositor does not grant multi-step workflow or input permissions through the portal, DeskDive returns an explicit error instead of silently pretending an action succeeded.

Portal authorization requests use `PersistMode::ExplicitlyRevoked` with a 20 s bounded consent timeout and store the restore token with mode `0600` at `$XDG_STATE_HOME/deskdive/wayland-restore-token` (falling back to `~/.local/state/deskdive/wayland-restore-token`). The token is only stored when both pointer and keyboard access were granted. On GNOME, turn on **Allow Remote Interaction** in the dialog; otherwise the session is capture-only and DeskDive asks again on the next launch.

## Physical takeover

Moving the mouse or pressing a key pauses DeskDive only if it can read `/dev/input/event*`. On most distributions that requires membership in the `input` group:

```sh
sudo usermod -aG input "$USER"   # then log out and back in
```

This also lets other programs you run read your keyboard and mouse. Without it, DeskDive still works, but only `deskdive stop` or the HUD can interrupt it.

`deskdive self-check` and `deskdive doctor` report this under `takeover`, and `run` and `mcp` log a warning at startup when takeover is off. Devices plugged in later are picked up within about a second.
