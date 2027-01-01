---
name: deskdive
description: Linux, macOS ve Windows icin yerel Rust tabanli acik kaynak OpenAI Skydive alternatifi. Mevcut kodlama ajani aboneliginizi kullanin, 25 MiB altinda tek dosya.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>OpenAI Skydive icin yerel Rust tabanli acik kaynak alternatif. Hali hazirda odediginiz kodlama ajani veya modele 25 MiB altinda tek dosyayla masaustu kontrolu ekleyin.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <strong>Türkçe</strong></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/tr/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#hizli-baslangic">Hizli baslangic</a> · <a href="#uc-kullanim-yolu">Kullanim</a> · <a href="#deskdive-vs-openai-skydive">Karsilastirma</a> · <a href="#sss">SSS</a></p>

<img alt="DeskDive Google Chrome ve Excalidraw uzerinde calisiyor; HUD ekran goruntulerinde gizli ve kontrol aninda geri alinabiliyor" src="../../assets/deskdive-demo.gif" width="880">

<sub>Masaustu kaydi (onceki arayuz klibi): yuzen HUD ekran goruntulerinde gorunmez ve istediginiz an kontrolu geri alabilirsiniz.</sub>

</div>

- **Mevcut aboneliginizi kullanin.** Tek komutla Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity veya GitHub Copilot CLI ile baglanin ya da kurulu CLI aracinizi `deskdive agent <cli>` ile baslatin. Ek API anahtari gerekmez.
- **Gercek zamanli ses ve gorsel modeller, yerel veya bulut.** OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o ya da Anthropic, DeepSeek, Gemini, Ollama ve OpenAI uyumlu uclara baglanin.
- **Acilir pencere yok, aninda durdurma.** Fareyi oynatmak, bir tusa basmak veya `deskdive stop` calistirmak basili tuslari hemen birakir ve islemi durdurur.
- **25 MiB altinda tek yerel Rust dosyasi.** Linux paketi X11 ve Wayland destegini tek dosyada sunar; macOS ve Windows surumlerinde gomulu tarayici yoktur.

---

## Hizli baslangic

### Dogrudan kurulum (Linux, macOS, Windows)

```sh
# Linux veya macOS (Linux paketi X11 ve Wayland icerir)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Anahtar eklemeden once ortami kontrol edin (`self-check` cevrimdisi calisir; `doctor` yerel kurulumu inceler):

```sh
deskdive self-check
deskdive doctor --json
```

### Kodlama ajaninizi baglayin (onerilen)

```sh
deskdive connect claude-code
# Diger desteklenenler: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

Ya da bu metni kodlama ajaniniza yapistirin (`npx skills add lymvista/DeskDive` mevcut):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>v0.6.0-rc2 dogrudan arsivler, kaynak koddan derleme, SHA256SUMS ve isletim sistemi notlari</summary>

| Platform | Archive (`SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: GitHub Actions build; verify checksums against [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc2/SHA256SUMS)
- **macOS**: Unsigned and not notarized yet. Check `SHA256SUMS`, run `xattr -d com.apple.quarantine "$(command -v deskdive)"`, then grant permissions. [docs/macos.md](../../docs/macos.md)
- **Linux X11 / Wayland**: Single Linux binary covers X11 and Wayland (`GLIBC 2.39`). [docs/wayland.md](../../docs/wayland.md)
- Official downloads only on GitHub Releases and `deskdive.dev`. Signing status: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status)

```sh
# Build from source (Rust 1.95+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

</details>

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/tr/">v0.6.0-rc1 note</a>.</sub>

---

## Uc kullanim yolu

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **Kodlama ajaninizin icinde**: `deskdive connect <host>` komutunu bir kez calistirin. Aboneliginiz aynen kalir; ekran gormeyi, tiklamayi, yazmayi ve hedef isaretlemeyi ekler.
2. **Kurulu CLI aracini DeskDive ile baslatin**: `deskdive agent <cli>` kendi giris ve izinlerini koruyarak masaustu araclarini baglar.
3. **Kendi modelinizle dogrudan calistirin**: `deskdive run` kullanin ya da tiklama yapmadan ekran incelemek ve adimlari isaretlemek icin `deskdive plan` ve `deskdive guide` deneyin.

---

## Gelistiriciler neden DeskDive tercih ediyor

- **Odediginiz aboneligi koruyun.** Tek komutla Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity veya GitHub Copilot CLI ile baglanin. Girisiniz, izinleriniz ve planiniz bozulmaz; ikinci bir API faturasi cikmaz.
- **Motor bagimliligi olmadan ses ve gorsel modeller.** Cift yonlu sesli modellere ve standart HTTP gorsel modellere (yerel veya bulut) dogrudan baglanir. Cikarim motorlari disarida kalir; model guncellemeleri DeskDive surumunu beklemez.
- **Isletim sistemi duzeyinde insan onceligi.** Eski onay pencereleri kaldirildi. Yerel giris kancalari fare veya klavye hareketini yakalayip basili tuslari aninda birakir, HUD ekran goruntulerinde gizlenir ve `[boundaries]` ozel uygulamalari ve bolgeleri ayirir.
- **Her masaya sigacak kadar kucuk.** Tum surum dosyalari Windows, macOS (Apple Silicon ve Intel) ve Linux (X11 ve Wayland tek dosyada) icin 25 MiB altinda kalir. Electron veya gomulu tarayici yoktur; her indirme `SHA256SUMS` icerir.
- **Kucuk yeniden insa ve %100 kara kutu test.** Acik kod 320.573 satirdan 34.422 satira indi ve dort odakli crate yapisina ayrildi. `crates/` icinde kirilgan birim testleri yoktur; `tests/blackbox/` derlenen gercek dosyayi Linux, macOS ve Windows CI uzerinde uctan uca calistirir.

---

## Yapi

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| Dizin | Sorumluluk |
| --- | --- |
| `crates/deskdive-core` | Oturum durumu, saat, zaman cizelgesi, yonlendirme topolojisi ve acik `[boundaries]`. |
| `crates/deskdive-platform` | Linux (X11/Wayland), macOS (14.2+) ve Windows yerel yakalama, ses, giris ve fiziksel durdurma kancalari. |
| `crates/deskdive-adapters` | Model protokolleri, arac ayristirma, SQLite bellek, stdio MCP, yerel IPC, yapilandirma, kimlik bilgileri ve istege bagli kayit. |
| `crates/deskdive` | CLI komutlari, yuzen HUD ve calisma zamani baglantisi. |
| `tests/blackbox/` | Derlenen `deskdive` dosyasini 3 isletim sisteminde uctan uca dogrulayan bagimsiz testler. |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Lisans | `MIT OR Apache-2.0` | Kapali kaynak |
| Modeller ve ucretlendirme | Ajan abonelikleri, yerel modeller veya uyumlu uclar | Yalnizca OpenAI modelleri |
| Platformlar | Linux (X11 ve Wayland), macOS, Windows | macOS ve Windows (Linux yok) |
| Arayuzler | CLI, 7 host icin MCP, CLI baslatici, ekran kaydi | Masaustu uygulama arayuzu |
| Kontrol devri ve sinirlar | OS kancalari aninda durdurur, HUD gizli, acik `[boundaries]` | Uygulama ici oturum kontrolleri |
| Dogrulama ve test | 3 isletim sisteminde gercek dosyaya karsi %100 kara kutu test | Kapali kaynak |
| Dagitim | Tek Rust dosyasi (`<= 25 MiB`) | Kapali masaustu uygulamasi |

---

## Katki ve isbirligi

DeskDive iki net aliskanlik sayesinde bakimi kolay kalir:

1. **Gercek dosya uzerinde kara kutu testleri.** `crates/` icine birim testi koymuyoruz. Her hata duzeltmesi, once kalan ve sonra gecen bir `tests/blackbox/` testiyle gelir.
2. **Rebase yukunu azaltan iki hatli PR akisi.**
   - **Kucuk duzeltmeler (dogrudan birlestirme):** odakli hata duzeltmeleri, yerel OS veya protokol duzeltmeleri, kara kutu testleri, host entegrasyonlari ve belgeler (kisi basina en fazla 3 acik PR).
   - **Buyuk degisiklikler (`queued-for-consolidation`):** yeni ozellikler, bagimliliklar, cekirdek sozlesmeleri veya CI degisiklikleri once bir Issue ile hizalanir; ardindan `Co-authored-by` ve Release Notes kredisiyle sonraki surume eklenir.

**Gercek cihaz raporlarinin en cok yardim ettigi alanlar:** macOS 14.2+, Linux Wayland (Hyprland, KDE, GNOME, Sway), Windows coklu ekran DPI/UIA ve canli WebSocket / yerel gorsel sunucu gecikmesi. Ayrintilar: [CONTRIBUTING.md](../../CONTRIBUTING.md) ve [GOVERNANCE.md](../../GOVERNANCE.md).

---

## SSS

- **Yeni API anahtari gerekiyor mu?** Desteklenen 7 kodlama ajanindan birini kullaniyorsaniz hayir.
- **GPU gerekiyor mu?** Hayir. `self-check`, `doctor` ve bulut ya da ajan kurulumlari CPU uzerinde calisir.
- **Bir islemi hemen nasil durdururum?** Fareyi oynatin, bir tusa basin veya `deskdive stop` calistirin.
- **Resmi indirmeler nerede?** Yalnizca GitHub Releases ve `deskdive.dev`, `SHA256SUMS` ile dogrulayarak indirin.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Resmi site: [deskdive.dev](https://deskdive.dev/tr/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
