# macOS guide

Official macOS archives target `MACOSX_DEPLOYMENT_TARGET=14.2` for both Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`).

## Install and first run

```sh
curl -fsSL https://deskdive.dev/install.sh | sh
xattr -d com.apple.quarantine "$(command -v deskdive)"
deskdive self-check
deskdive doctor --json
```

Grant **Screen Recording** and **Accessibility** permissions in System Settings, Privacy & Security, then restart your terminal so DeskDive can observe windows and inject input.

## Backends used

- Capture, Accessibility, and Vision: `cidre` (`sc`, `ax`, `vn`, `macos_14_2`).
- Audio: `cpal` + `aec3` + `rubato` + `earshot`.
- Credentials: macOS Keychain via `keyring`.

## Signing status

macOS binaries are currently unsigned and not notarized. Always verify `SHA256SUMS` from GitHub Releases before removing the quarantine attribute.
