# Troubleshooting

Common setup, permission, display, audio, and config issues in DeskDive.

## Config rejected on startup

DeskDive uses `version = 3` in `deskdive.toml`. If you are upgrading from `v0.5.x`:

- Set `version = 3` at the top of the file.
- Rename `[privacy]` to `[boundaries]` (`private_apps`, `blocked_apps`, `blocked_regions`).
- Remove `protect_password_managers` and `[routing].verify`.
- Remove `[shells.*].route = "relay"`; launch coding CLIs with `deskdive agent <cli>`.

Run `deskdive --config path/to/deskdive.toml doctor --json` to validate parsing.

## OpenCode config lives under `XDG_CONFIG_HOME`

`deskdive connect opencode` respects `XDG_CONFIG_HOME` when set to an absolute path and writes `<XDG_CONFIG_HOME>/opencode/opencode.json`. Pass `--host-config <path>` to target a custom file explicitly.

## Symlink or hard-link refusal on `connect`

`deskdive connect` refuses to replace symlinked or multi-hard-link config files to protect shared dotfiles. Pass `--host-config` pointing to the real target file.

## macOS blocked binary or blank captures

1. Verify `SHA256SUMS` from GitHub Releases.
2. Remove quarantine: `xattr -d com.apple.quarantine "$(command -v deskdive)"`.
3. Grant Screen Recording and Accessibility under System Settings, Privacy & Security, then restart your terminal.

## Linux Wayland prompts or missing capture

Run `deskdive doctor --json` to verify which backend is active (`x11` or `wayland`). Wayland requires a desktop portal (`xdg-desktop-portal`) and PipeWire. Override backend choice temporarily with `--session x11` or `--session wayland`, or clear a saved preference with `--forget-session`.

## Inspecting logs safely

Operational logs go to `stderr` or `--log-file <path>`, never `stdout`:

```sh
deskdive --log deskdive=debug --log-format jsonl --log-file deskdive.jsonl doctor --json
```

Strip usernames, hostnames, API keys, and local paths before sharing logs in an Issue or Discussion.

## Recording produces no MP4

`deskdive record` delegates video encoding to your system `ffmpeg` binary. Check `ffmpeg` availability in `deskdive doctor --json`.
