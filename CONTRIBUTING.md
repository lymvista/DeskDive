# Contributing to DeskDive

DeskDive is currently **solo-maintained**, built around a small core (~16 MB single native binary) and fast iteration. I genuinely welcome contributions and look forward to collaborating with others in the community — especially across Windows, macOS, Wayland compositors, and local model setups — to make DeskDive genuinely great together.

Because review bandwidth is limited to one maintainer, the lightweight guardrails below exist purely to keep discussions aligned and reviews fast, not to shut people out.

## Before opening a pull request

### Issue-first (`accepted` label required)

Open an issue first and wait for a maintainer to add the **`accepted`** label before opening a PR for any of the following:

- New features, CLI flags, config formats, model adapters, desktop/compositor/audio backends, or protocol changes
- New or updated dependencies (`Cargo.toml` / `Cargo.lock`)
- Changes to core control, overlay, driver, trait, or workflow infrastructure (`src/control/`, `src/overlay/`, `src/desktop/driver.rs`, `src/desktop/mod.rs`, `src/models/mod.rs`, `src/audio/mod.rs`, `src/mcp/mod.rs`, `.github/workflows/`)
- Any PR modifying more than **120 non-lockfile lines** or more than **3 files**

Link the accepted issue in your PR description (e.g., `Fixes #123`). Unsolicited PRs in these categories are labeled `needs-issue-approval` and will not be reviewed or run through maintainer-approved CI until an accepted issue is linked.

### Small bug-fix fast track (no prior issue required)

Focused single-bug fixes (`<= 120` non-lockfile lines, `<= 3` files, zero new dependencies, outside core trait/workflow files listed above) with clear reproduction steps and verification may open a PR directly. Clear, well-tested real-world bug fixes that exceed these size thresholds may still be waived past issue-first at maintainer discretion (by adding the `accepted` label directly to the PR).

### Out-of-scope PRs

Unsolicited `README`/badge-only edits, repo-wide formatting sweeps, speculative refactors, or untested PRs are closed without review.

### Questions & setup help

Use [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) for installation questions, routing configs, and local model setups instead of opening an issue.

## AI-assisted contributions

**AI-assisted and AI-written code is welcome.** DeskDive evaluates contributions by correctness, scope, and verification — not by which editor or model helped write the patch.

Every PR using AI tools must meet the same standards:

1. Follow the issue-first (`accepted` label) or small bug-fix scope rules above.
2. Have a human review the full diff line by line, understand every line changed, and be able to explain it.
3. Actually test the modified behavior (automated checks plus real hardware or concrete reproduction where applicable).
4. Briefly note the tool/model used and what was verified in the PR template.

Unreviewed or untested PRs (whether written by a human or AI), or diffs padded with unrelated defensive refactors, may be closed without review.

## Review cadence

- DeskDive is reviewed on a **periodic batch cadence** aligned with the active release milestone.
- PRs with incomplete templates, missing verification, failing CI, or merge conflicts are paused (`needs-info`) rather than reviewed round by round.
- Valid proposals outside the active milestone may be labeled `deferred` and parked without active review until that milestone opens.
- Items left in `needs-info` or `needs-issue-approval` without updates are automatically closed after **14 days**.

## Architecture

- Implement desktop, HUD, and audio changes behind [`DesktopBackend`](src/desktop/mod.rs),
  [`Overlay`](src/overlay/mod.rs), and [`AudioBackend`](src/audio/mod.rs).
  Keep model adapters behind [`Brain`, `Motor`, and `Verify`](src/models/mod.rs).
- Keep platform code in target-specific modules. Gate Wayland and compositor
  support behind `--features wayland`. Report unsupported capabilities in
  `Capabilities` and `deskdive doctor`.
- Keep the default release build near 16 MB as a single binary. Record the
  release-size impact of new dependencies in the PR.

## Safety and protocols

- Physical mouse or keyboard input must let the user take over immediately.
  HUD `Stop` and double-Escape must release held inputs. Leave `input_injection`
  unavailable on backends that cannot demonstrate both guarantees.
- Destructive actions require a physical click on `Confirm` in the local HUD.
  MCP requests, model output, and synthetic input must never bypass this gate.
- Exclude the HUD from screenshots and restore it after capture, including on
  error or cancellation.
- `deskdive mcp` owns stdin and stdout. Write only newline-delimited JSON-RPC
  to stdout, send diagnostics to stderr, and never prompt on a TTY.
- External command backends are opt-in through validated local TOML. Pass
  arguments as argv arrays and forbid `sh -c` interpolation. Bound execution
  time, reap child processes, and use environment variable names for credentials.

## Verification

Use Rust 1.89 or newer. Run these checks for your platform before submitting:

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh -n scripts/install.sh
```

On Linux, use Xvfb for the tests and check the Wayland feature build as well:

```sh
cargo clippy --locked --all-targets --features wayland -- -D warnings
xvfb-run -a cargo test --locked
xvfb-run -a cargo test --locked --features wayland
```

Report the OS, hardware or compositor, and observed before/after results for real desktop testing. Include exact commands and results for automated tests, builds, and lints, and state clearly what remains unverified. Never commit API keys, model weights, virtual environments, or private screen recordings.

## Licensing

Contributions are licensed under `MIT OR Apache-2.0`. Keep direct and transitive
dependencies compatible with both licenses and exclude GPL and AGPL dependencies.
The core binary must run without Python or Node.js.
