## Related Issue (optional)

<!-- Track 1 (direct PRs welcome): narrow bug fixes, localized OS backend fixes, focused protocol adapter fixes, black-box tests in tests/blackbox/, docs, and translations. Keep at most 3 open PRs per contributor. -->
<!-- Track 2 (queued for consolidation by default): large features, new backends, crates/deskdive-core/ state changes, Cargo.toml dependencies, or workflow changes. Open an Issue or Discussion first; absorbed work keeps Co-authored-by and release-notes credit. -->
Issue:

## Summary

<!-- Describe what changed and why in your own words. Keep each PR focused on a single concern. -->

## Verification

- **Real hardware or repro** (OS, display/compositor, before vs after result):
- **Automated checks** (`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo build --locked --bin deskdive`, `cargo test --manifest-path tests/blackbox/Cargo.toml`):
- **Unverified** (anything you could not test on your machine):

## AI Assistance

<!-- Focused, verified AI-assisted code is welcome. Write "None", or briefly note the tool/model used and what was tested. Write PR descriptions and review replies in your own words. -->

## Checklist

- [ ] Change stays focused on a single concern (within 3 open PRs per contributor), keeps `crates/` free of in-crate tests, keeps `crates/deskdive-core/` free of OS or SDK dependencies, and notes any binary-size impact (`<= 25 MiB` stripped ceiling).
- [ ] Automated checks and relevant reproduction or hardware verification passed before opening this PR.
- [ ] If AI tools were used, I noted the tool/model and what was tested above, and wrote this summary in my own words.
- [ ] Diff contains no secrets, unrelated formatting/refactors, or license-incompatible dependencies (`MIT OR Apache-2.0`).
