# DeskDive Governance

DeskDive is currently maintained by its creator on a primary Linux X11 workstation. The project uses a **two-track contribution model with a strict merge bar**: small, focused bug fixes, localized platform fixes, targeted diagnostics fixes, black-box tests, and docs are merged directly (keep no more than 3 open PRs at a time per contributor). Larger features, new OS backend modules under `crates/deskdive-platform/src/{linux,macos,windows}/`, changes to `crates/deskdive-core/`, `crates/deskdive-adapters/src/mcp.rs`, `crates/deskdive-adapters/src/duplex_session.rs`, `Cargo.toml`, or `.github/workflows/` are queued by default (`queued-for-consolidation`) for cohesive architectural consolidation in an upcoming release, with full `Co-authored-by` and release-notes attribution when absorbed. Maintainers retain an `accepted` exception for pre-aligned or verified platform contributions. Merge standards for physical takeover, explicit `[boundaries]`, the `<= 25 MiB` single-binary ceiling, `MIT OR Apache-2.0` licensing, and automated plus real-hardware verification stay strict.

## Where collaborators help most

Because one workstation cannot cover every desktop stack, real-hardware help and code review are especially valuable in these areas:

- **macOS**: ScreenCaptureKit capture, Retina / HiDPI HUD scaling, Accessibility, and `CGEventTap` input handling on macOS `14.2+`.
- **Linux Wayland**: Hyprland, KDE Plasma, GNOME / portal capture, `wlr-layer-shell` HUD surfaces, and `evdev` takeover monitoring inside the unified Linux binary.
- **Windows**: Multi-monitor DPI capture, WASAPI audio, Win32 `SendInput` and UIAutomation, and `deskdive doctor --json` checks.
- **Model routing and local inference**: WebSocket duplex protocols (`minicpm-o-realtime`, `openai-realtime`, `gemini-live`, `qwen-omni-realtime`, `local-duplex`), HTTP adapters, local OpenAI-compatible endpoints, and real-world latency reports.

## Testing and reviews count as core contributions

Checking out an open PR on your own machine, running `deskdive doctor --json` and desktop checks, and posting concrete before/after observations in the PR thread is just as valuable as writing Rust code. Verified real-hardware reports directly unblock merges across macOS, Wayland compositors, and multi-monitor Windows setups.

## Contributor roles

### Triage Collaborator

Granted via GitHub's native `Triage` repository role:

- **Scope**: Label issues and PRs, help reproduce bug reports, close clear duplicates, and review or test open PRs. Does not grant push access to `main`, merge permissions, or access to release secrets.
- **Path**: Open to contributors with 2+ well-verified merged PRs or consistent, high-signal hardware testing and code reviews.

### Platform Maintainer

- **Scope**: Helps review, test, and guide PRs in a dedicated platform or subsystem area (such as macOS, Wayland/KDE/Hyprland, or Windows) after collaborating smoothly over a few weeks.
- **Safeguards**: `main` stays protected by required cross-platform CI checks and review rules. Release publishing, release credentials, core safety invariants (physical takeover and explicit `[boundaries]`), licensing, and final roadmap decisions remain with the repository owner.

## How to get involved

Leave a short note in [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions), mention your platform setup and interest directly in an issue or PR comment, or message `lymvista` on X at [@ylfogo](https://x.com/ylfogo).
