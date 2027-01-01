# Getting started

Install DeskDive, verify your machine offline, and connect your existing coding agent or model route.

## 1. Install

Linux or macOS (the Linux archive supports both X11 and Wayland):

```sh
curl -fsSL https://deskdive.dev/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://deskdive.dev/install.ps1 | iex
```

From source (Rust 1.95+):

```sh
cargo install --locked --git https://github.com/lymvista/DeskDive
```

Verify downloads against `SHA256SUMS` from GitHub Releases. On macOS, run `xattr -d com.apple.quarantine "$(command -v deskdive)"` after verifying checksums, then grant Screen Recording and Accessibility permissions.

## 2. Check your machine offline

```sh
deskdive self-check
deskdive doctor --json
```

`self-check` performs local checks without contacting any network host. `doctor --json` inspects display, audio, accessibility, `ffmpeg`, and any configured model endpoints.

## 3. Connect your coding agent (recommended)

Reuse the coding-agent subscription you already pay for with zero extra API key:

```sh
deskdive connect claude-code
# Supported: claude-code, codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

To remove the entry later:

```sh
deskdive disconnect claude-code
```

Alternatively, launch an installed coding CLI directly from DeskDive while keeping its own login and permissions:

```sh
deskdive agent claude
```

## 4. Or run standalone with your own model

Copy [deskdive.example.toml](../deskdive.example.toml) to `~/.config/deskdive/deskdive.toml` (or pass `--config path/to/deskdive.toml`), set the environment variable referenced by `api_key_env` if using a cloud provider, and run:

```sh
deskdive plan --task "Describe what is on screen"
deskdive guide --task "Highlight the export button without clicking"
deskdive run --task "Open settings and check the audio output device"
```

## 5. Stop immediately

Move your physical mouse, press a key, or run:

```sh
deskdive stop
```

Held mouse buttons and modifier keys are released right away.
