# Windows guide

Official Windows releases target `x86_64-pc-windows-msvc` and include embedded PE `VERSIONINFO` metadata (`DeskDive` / `deskdive.exe`).

## Install and verify

```powershell
irm https://deskdive.dev/install.ps1 | iex
deskdive self-check
deskdive doctor --json
```

Or download `deskdive-x86_64-pc-windows-msvc.zip` from GitHub Releases and verify its checksum:

```powershell
Get-FileHash -Algorithm SHA256 .\deskdive-x86_64-pc-windows-msvc.zip
```

## Backends used

- Capture: `windows-capture` (Windows Graphics Capture).
- Semantics and input: `uiautomation`.
- Audio: `wasapi` (native WASAPI loopback and mic capture).
- Credentials: Windows Credential Manager via `keyring`.
- Local IPC: named pipes via `interprocess`.

## Signing status

Windows releases ship unsigned with `SHA256SUMS` while SignPath release signing completes setup. Always verify checksums before running the binary.
