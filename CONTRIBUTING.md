# Contributing to DeskDive

DeskDive is built as a small four-crate Rust workspace (single native binary with a `<= 25 MiB` ceiling across Linux, macOS, and Windows). Because the primary maintainer's workstation runs Linux X11, community contributions across macOS, Windows, Wayland compositors, and local model setups are essential. See [`GOVERNANCE.md`](GOVERNANCE.md) for priority areas and contributor roles.

DeskDive follows a **two-track contribution model**: narrow, verified fixes are merged directly, while larger features and core-area changes are queued by default (`queued-for-consolidation`) for batch architectural consolidation in an upcoming release so contributors do not spend time repeatedly rebasing. Safety, licensing, binary-size, and verification standards stay strict.

## Before opening a pull request

### Track 1: Direct PRs (welcome and merged directly)

You do not need prior issue approval before opening a PR for:

- Narrow bug fixes with clear reproduction steps and verification
- Localized macOS, Windows, or Linux Wayland (Hyprland, KDE Plasma, GNOME) fixes
- Focused diagnostics or adapter fixes with black-box tests
- Lightweight coding-agent host integration fixes (`connect` / `disconnect`)
- Accurate documentation updates, translations, or typo fixes

### Track 2: Large features and core-area changes (queued for consolidation by default)

For any of the following, please open a concise Issue, concrete hardware reproduction, or lightweight prototype first rather than investing in a full pull request:

- New OS backend modules under `crates/deskdive-platform/src/{linux,macos,windows}/`
- Changes to `crates/deskdive-core/` (owner state machine, clock, timeline, topology, boundaries, ports)
- Changes to `crates/deskdive-adapters/src/mcp.rs` or `crates/deskdive-adapters/src/duplex_session.rs`
- Changes to `Cargo.toml` dependencies that affect the `<= 25 MiB` binary ceiling or licensing
- Changes to `.github/workflows/`
- Large cross-cutting features (`size/L`, over 400 non-lockfile lines)

Large external feature PRs carry long-term maintenance costs, so by default they are labeled `queued-for-consolidation` and paused without requiring repeated rebases. When related proposals accumulate for an upcoming release, maintainers absorb them cohesively from the top-level design. Every incorporated issue, reproduction, prototype, or PR keeps contributor attribution via `Co-authored-by` trailers, linked issues and PRs, and release-notes credit.

Maintainers retain an `accepted` exception to merge pre-aligned or verified platform contributions directly when that keeps the codebase clean.

### Keep no more than 3 open PRs at a time

Keep no more than **3 open PRs** at a time per contributor. See an open PR through before opening another batch.

### Label guide

- **`bug`**, **`help wanted`**, **`accepted`**: open for focused direct PRs.
- **`queued-for-consolidation`**, **`needs-design-alignment`**, **`deferred`**: queued for consolidation or paused pending alignment. Please do not open duplicate large PRs or rebase repeatedly while they wait.

### Usually not merged

- Untested non-trivial changes
- Sweeping style-only rewrites that do not fix behavior or performance
- Multi-topic PR bundles or unaligned giant refactors
- Changes that break the `<= 25 MiB` binary ceiling or physical takeover guarantees
- Code or claims the submitter cannot explain or verify
- Drive-by repo-wide formatting sweeps or unsolicited badge-only edits

### Questions and setup help

Use [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) for installation questions, routing configs, and local model setups instead of opening an issue.

Community expectations are in the [Code of Conduct](CODE_OF_CONDUCT.md). Keyboard, contrast, and known barriers are documented in the [Accessibility Statement](ACCESSIBILITY.md).

## Your first pull request

DeskDive uses the fork-and-pull-request workflow against `main`. Work on one issue at a time: one branch and one pull request per issue.

```sh
git clone https://github.com/<your-username>/DeskDive.git
cd DeskDive
git remote add upstream https://github.com/lymvista/DeskDive.git
git fetch upstream
git switch -c fix-123-hud-scale upstream/main
```

Push your branch and open a pull request completing the [pull request template](.github/PULL_REQUEST_TEMPLATE.md). After it merges, refresh `main`:

```sh
git switch main
git pull upstream main --ff-only
git push origin main
```

**Windows:** These commands work in PowerShell. Use `scripts/install.ps1` when installing.

## AI-assisted contributions

**AI-assisted and AI-written code is welcome.** DeskDive evaluates contributions by working behavior, narrow scope, and verification results, not by which editor or model helped write the patch.

Every PR using AI tools must meet the same standards:

1. Keep the change focused on a single concern (and submit an Issue, reproduction, or lightweight prototype first for large features or core-area changes).
2. Submit a working, verified change with automated checks plus real hardware testing or a before/after reproduction where applicable.
3. Write your PR description and review replies in your own words rather than pasting raw AI-generated commentary, and briefly note the tool or model used and what was tested in the PR template.

Autonomous unreviewed agent PRs, bulk-scanning issues or comment floods, untested PRs, or diffs padded with unrelated refactors may be closed without review. Do not direct other users in issues or PR comments to run unmerged commits or binaries from a personal fork.

## Review cadence and community testing

- Focused Track 1 PRs are reviewed on a regular cadence prioritized by milestone and impact, especially verified real-hardware platform fixes.
- Passing CI is the entry floor, not the sole merge bar: diffs are also checked for architectural fit, scope discipline, accurate docs, and clean black-box regression tests.
- Keep diffs small and focused; PRs with missing verification, failing CI, or merge conflicts may be labeled `needs-info` (auto-closed after **30 days** of inactivity, always reopenable).

## Architecture

DeskDive uses a four-crate Rust workspace (Edition 2024, MSRV `1.95`):

- `crates/deskdive-core`: pure domain core (`Owner`, `SessionClock`, `OmniTimeline`, `Topology`, `UserBoundaries`, and port traits). Keep it free of OS windowing, HTTP, WebSocket, and subprocess code.
- `crates/deskdive-platform`: native OS audio, capture, input, takeover monitors, DSP, and HUD rasterization across Linux (X11 and Wayland in a single binary), macOS, and Windows.
- `crates/deskdive-adapters`: model wire adapters, `ToolCodec`, SQLite cold-tier memory (`rusqlite`), stdio MCP (`rmcp`), local IPC (`interprocess`), config (`figment`), credentials (`keyring`), structured logging (`tracing-appender`), and opt-in MP4 recording (`ffmpeg-sidecar`).
- `crates/deskdive`: CLI (`clap`), HUD (`winit`, `tray-icon`, `cosmic-text`), and runtime orchestration.

Keep platform code in target-specific modules under `crates/deskdive-platform/src/{linux,macos,windows}/`. Keep Linux X11 and Wayland support unified in the default build (no separate Wayland feature flag). Keep the release binary under the `<= 25 MiB` (`26,214,400 B`) ceiling across Linux, macOS, and Windows, and note the release-size impact of any dependency change in your PR.

## Safety and protocols

- Physical mouse or keyboard input must let the user take over immediately and release held inputs. HUD `Stop`, `deskdive stop`, and MCP `session_stop` must cancel pending work cleanly.
- Explicit `[boundaries]` (`private_apps`, `blocked_apps`, `blocked_regions`) must be enforced before dispatch.
- `deskdive mcp` owns stdin and stdout. Write only newline-delimited JSON-RPC to stdout, send diagnostics to stderr or `--log-file`, and never prompt on a TTY.
- Keep docs, `deskdive.example.toml`, and privacy disclosures accurate for actual runtime behavior.

## Verification

Use Rust `1.95` or newer (CI uses `1.101.0`). Run the exact checks used by `.github/workflows/ci.yml`:

```sh
cargo fmt --all --check
cargo fmt --manifest-path tests/blackbox/Cargo.toml --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --manifest-path tests/blackbox/Cargo.toml --all-targets -- -D warnings
cargo build --locked --bin deskdive
cargo test --manifest-path tests/blackbox/Cargo.toml
sh -n scripts/install.sh
```

On Linux headless environments, prefix the black-box test run with `xvfb-run -a`.

Tests live strictly as standalone black-box suites under `tests/blackbox/tests/` (`smoke.rs`, `cli_secrets_codec.rs`, `platform_backends.rs`, `duplex_protocols.rs`, `mcp_and_hosts.rs`, `repo_hygiene.rs`). Report your OS, hardware or compositor, and observed before/after results for real desktop testing, along with what remains unverified. Never commit API keys, model weights, virtual environments, or private screen recordings.

## Licensing

Contributions are licensed under `MIT OR Apache-2.0`. Keep direct and transitive dependencies compatible with both licenses and exclude GPL and AGPL dependencies. The core binary must run without Python or Node.js.
