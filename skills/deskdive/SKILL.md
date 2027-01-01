---
name: deskdive
description: Set up and connect DeskDive (native Rust desktop control under 25 MiB) to your coding agent over stdio MCP without altering existing providers or subscriptions.
---

# DeskDive Setup Skill

Use this guide when a user asks you to install DeskDive and connect it to their coding agent.

## Hard rules

- Never modify the user's existing model providers, API keys, or environment variables.
- Never print secret values or copy local paths into Issues or PRs.
- Official downloads ONLY from `https://deskdive.dev/` and `https://github.com/lymvista/DeskDive/releases`. (`deskdive.org` is an unofficial third-party site not affiliated with DeskDive.)

## Steps

1. **Install the binary** (verify `SHA256SUMS` automatically):
   - Linux or macOS (single Linux binary covers both X11 and Wayland):
     ```sh
     curl -fsSL https://deskdive.dev/install.sh | sh
     ```
   - Windows PowerShell:
     ```powershell
     irm https://deskdive.dev/install.ps1 | iex
     ```
   - On macOS, after checksum verification:
     ```sh
     xattr -d com.apple.quarantine "$(command -v deskdive)"
     ```

2. **Check the machine before configuring any keys**:
   ```sh
   deskdive self-check
   deskdive doctor --json
   ```
   `self-check` stays strictly offline. `doctor` checks local display, audio, accessibility, and `ffmpeg`.

3. **Register stdio MCP with the user's coding agent** (choose the matching host):
   ```sh
   deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>
   ```
   - To preview JSON without touching config files: `deskdive mcp --print-config`.
   - To undo later: `deskdive disconnect <host>`.
   - `deskdive connect opencode` respects `XDG_CONFIG_HOME` when set to an absolute path.
   - `connect` refuses symlinked or multi-hard-link files; pass `--host-config <PATH>` to edit the real target file.

4. **Six MCP tools exposed**:
   - `desktop_observe`
   - `desktop_act`
   - `overlay_annotate`
   - `session_status`
   - `session_resume`
   - `session_stop`

5. **Stopping automation**:
   Moving the physical mouse, pressing a key, calling `session_stop`, or running `deskdive stop` stops the session and releases held inputs immediately.
