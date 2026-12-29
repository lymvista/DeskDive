---
name: deskdive
description: Lựa chọn mã nguồn mở viết bằng Rust gốc thay thế OpenAI Skydive cho Linux, macOS và Windows. Một binary đã strip dưới 25 MiB, chụp màn hình dưới 6 ms, MCP qua stdio cho coding agent, tạm dừng khi người dùng chạm phím/chuột và cổng Confirm cục bộ.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Lựa chọn mã nguồn mở viết bằng Rust gốc thay thế OpenAI Skydive. Trao cho mọi mô hình AI hay coding agent đôi mắt và đôi tay trên desktop, gói trong một binary dưới 25 MiB.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <strong>Tiếng Việt</strong></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#bắt-đầu-nhanh">Bắt đầu nhanh</a> · <a href="#đo-trên-4-môi-trường-desktop">Số đo</a> · <a href="#deskdive-so-với-openai-skydive">DeskDive so với Skydive</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive điều khiển Google Chrome và Excalidraw, HUD được loại khỏi ảnh chụp, hộp thoại Confirm cục bộ và dừng ngay lập tức" src="../../assets/deskdive-demo.gif" width="880">

<sub>Chạy thật trên desktop: HUD nổi được ẩn khỏi ảnh chụp, hành động rủi ro dừng lại ở hộp thoại Confirm cục bộ, và Stop phản hồi trong khoảng 11 ms.</sub>

</div>

- **Tốc độ Rust gốc, không phình vì Electron.** Một binary đã strip dưới `25 MiB` nói chuyện trực tiếp với API của Linux, macOS và Windows (chụp X11 1080p dưới `6 ms`, xác nhận dừng trong khoảng `11 ms`, mặc định không cần GPU).
- **Sinh ra cho coding agent và mọi mô hình của bạn.** Kết nối `Claude Code`, `Codex`, `OpenCode`, `Cursor`, `Antigravity` hoặc `GitHub Copilot CLI` qua MCP stdio (`6` host), khởi chạy CLI đã cài sẵn từ DeskDive, hoặc chạy cục bộ với `Ollama`, `DeepSeek`, hay `Gemini Live`.
- **Quyền kiểm soát vẫn ở bạn.** Di chuột hay bấm phím là tự động hóa tạm dừng và nhả phím đang giữ ngay lập tức. Hành động rủi ro cao dừng ở hộp thoại `Confirm` cục bộ mà công cụ MCP không thể bấm hay vượt qua.

---

## Bắt đầu nhanh

### Cài đặt bằng coding agent của bạn (khuyến nghị)

Dán đoạn này vào Claude Code, Codex, OpenCode, Cursor, Antigravity hoặc GitHub Copilot CLI (hoặc chạy `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

#### Thử nhờ agent của bạn

- "Xem tab trình duyệt đang mở, kiểm tra vì sao thanh bên bị chồng lấn trên màn hình hẹp, rồi sửa CSS."
- "Mở hộp thoại cài đặt của app cục bộ, đi qua luồng xuất dữ liệu và báo lại bất kỳ nút nào bị hỏng."
- "Dùng chế độ Guide để làm nổi bật chỗ tôi cấu hình quy tắc proxy mà không bấm vào đâu cả."
- "Theo dõi cửa sổ terminal đang chạy bản build và báo cho tôi khi nó xong hoặc gặp lỗi."

### Cài trực tiếp (Linux, macOS, Windows)

```sh
# Linux hoặc macOS (bản phát hành Linux đã gồm hỗ trợ Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Kiểm tra mức sẵn sàng trước khi thêm bất kỳ API key nào (lưu ý `self-check` hoàn toàn offline; `doctor` sẽ thăm dò các endpoint đã cấu hình):

```sh
deskdive self-check
deskdive doctor --json
```

<details>
<summary>Gói phát hành trực tiếp v0.5.2, build từ mã nguồn, SHA256SUMS và lưu ý lần chạy đầu trên từng hệ điều hành</summary>

| Nền tảng | Gói phát hành (kèm `SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Bản phát hành được build qua GitHub Actions trong lúc hoàn thiện ký số production; hãy kiểm tra checksum với [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.5.2/SHA256SUMS)
- **macOS**: Chưa ký và chưa notarize. Chạy `xattr -d com.apple.quarantine "$(command -v deskdive)"` sau khi kiểm tra checksum, rồi cấp quyền Screen Recording và Accessibility. [docs/macos.md](../../docs/macos.md)
- **Linux X11 / Wayland**: Đã gồm `--features wayland`, nhắm `GLIBC 2.39` (Ubuntu 24.04). Người dùng KDE Plasma chạy `deskdive register` một lần. [docs/wayland.md](../../docs/wayland.md)
- Bản tải chính thức chỉ nằm trên GitHub Releases và `deskdive.dev`. Trạng thái ký số: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status)

```sh
# Từ mã nguồn (v0.5.2, Rust 1.89+; thêm --features wayland trên Linux)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

</details>

<sub>Nâng cấp từ v0.4? Đọc <a href="https://deskdive.dev/notes/v0-5-architecture/">ghi chú nâng cấp và kiến trúc v0.5.0</a>.</sub>

### Bốn cách dùng DeskDive

![Hai cách kết nối coding agent với DeskDive: MCP stdio chiều vào so với CLI agent_shell tiền cảnh chiều ra](../../assets/deskdive-agent-flow.png)

1. **Trao công cụ desktop cho coding agent qua MCP**: `deskdive connect claude-code` (cũng có `codex`, `opencode`, `cursor`, `antigravity`, `github-copilot`; 6 công cụ stdio và `workflow_v1` tối đa 12 bước với kiểm soát từng bước).
2. **Khởi chạy agent tiền cảnh đã cài sẵn từ DeskDive**: cấu hình `agent_shell` cho 14 CLI có tên + `custom` (mỗi CLI giữ nguyên xác thực và quyền của nó; xem [docs/host-protocol.md](../../docs/host-protocol.md#host-and-preset-compatibility-notes) để biết lưu ý theo từng CLI).
3. **Chạy cục bộ với Ollama**: định tuyến `brain` tới `http://127.0.0.1:11434`, đặt `max_session_micro_usd = 0` để chặn các lần gọi cloud tính phí, và giữ `motor`/`verify` cục bộ mặc định ([local-first](https://deskdive.dev/local-first/) · [giới hạn chi phí](https://deskdive.dev/skydive-cost-math/)).
4. **Giọng nói trực tiếp, chú thích, hoặc chế độ Guide**: làm nổi bật mục tiêu trên màn hình mà không bấm vào đâu cả (`Guide` không bao giờ bấm trừ khi bạn đổi chế độ).

| Chế độ / chính sách | Hành vi | Ranh giới |
| --- | --- | --- |
| `Standard` | Hỏi trước các bước rủi ro qua `Confirm` trên HUD cục bộ | Mặc định; MCP không thể duyệt `Confirm` |
| `Reduced` | Bỏ qua hỏi với các sửa đổi thường lệ | Quy tắc tường minh, từ chối, ô nhập được bảo vệ vẫn hoạt động |
| `Unattended` | Bỏ qua cả các hộp hỏi xác nhận mức tác động cao có sẵn | Chỉ khi khởi động cục bộ; tạm dừng sẽ đưa chế độ về `Standard` |
| `Guide` | Chỉ quan sát và chú thích trực quan | Không gửi thao tác nhập nào cho tới khi đổi chế độ |
| `Watch` | Kiểm tra điều kiện thụ động (mặc định tắt) | Tạm dừng có thể để `Watch`/ghi hình tiếp tục chạy cho tới khi dừng |

---

## Đo trên 4 môi trường desktop

![Kích thước binary bản phát hành chính thức của DeskDive và thời gian đo gốc trên từng nền tảng](../../assets/deskdive-benchmarks.png)

Binary bản phát hành chính thức đã strip nằm trong khoảng **`14.8-19.5 MiB`** trên Linux, macOS và Windows, đều dưới trần `25 MiB`.

| Nền tảng | Kích thước binary | Điểm đo nổi bật | Phạm vi hiện tại |
| --- | --- | --- | --- |
| **Linux X11** | `18.51 MiB` | Chụp 1080p `5.74 ms`, xác nhận dừng trong `10.74 ms` | Đủ chụp, input, HUD và Confirm cục bộ |
| **Linux Wayland** | `18.51 MiB` | KWin `ScreenShot2` `21.24 ms`, Sway co giãn `1.0-1.5x` | Chỉ chụp; input gốc chờ kiểm tra trên phần cứng thật |
| **macOS Apple Silicon** | `14.80 MiB` | Tiếp quản điều khiển `5.6-10.6 ms p50`, Vision OCR `60.7 ms` | Chụp và tỷ lệ hiển thị gốc; USB HID đang chờ triển khai |
| **Windows x64** | `19.50 MiB` | Nhả Escape `2.6 ms`, kiểm tra tiêu điểm UIA `69.1 ms` | Chụp và input gốc; chi tiết phần cứng trong tài liệu |

Ma trận build đầy đủ, bộ test và giới hạn phụ thuộc phần cứng: [docs/benchmarks.md](../../docs/benchmarks.md) · [inside-deskdive](https://deskdive.dev/inside-deskdive/).

---

## Kiến trúc

![Kiến trúc bốn lớp của DeskDive](../../assets/deskdive-how-it-works.png)

DeskDive giữ kiểm tra an toàn nằm ngoài mô hình. Mọi yêu cầu từ UI, CLI, host MCP hay agent tiền cảnh đều đi qua một daemon cục bộ duy nhất, nơi thực thi quyền và cổng `Confirm` cục bộ trước khi định tuyến tới các mô hình có thể thay thế và backend gốc của hệ điều hành. Xem [docs/architecture.md](../../docs/architecture.md).

---

## An toàn và ranh giới dữ liệu

| Lệnh / chế độ | Thứ rời khỏi máy này | Đích đến |
| --- | --- | --- |
| `deskdive self-check` | Không có gì (kiểm tra cục bộ hoàn toàn offline) | Máy cục bộ |
| `doctor` / `doctor --auth` | Thăm dò không xác thực / catalog HTTP có xác thực + bắt tay WS (không có media) | Endpoint đã cấu hình |
| `Ollama` cục bộ trên `127.0.0.1` | Không có gì rời thiết bị (host LAN THÌ rời thiết bị) | Loopback `127.0.0.1` |
| Cloud HTTP / Realtime API | Khung hình đã loại HUD, prompt, audio micro tuỳ chọn | URL nhà cung cấp đã cấu hình |

Không có analytics dựng sẵn hay trình tải báo cáo sự cố. Ma trận luồng dữ liệu đầy đủ, giới hạn `zeroize` và bảo đảm ghi log vận hành: [SECURITY.md](../../SECURITY.md) · [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).

---

## DeskDive so với OpenAI Skydive

| Khía cạnh | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Giấy phép | `MIT OR Apache-2.0` | Độc quyền |
| Mô hình | Mọi mô hình cục bộ hay cloud cho 5 vai | Chỉ mô hình OpenAI |
| Nền tảng | Linux (X11 & Wayland), macOS, Windows | App ChatGPT trên macOS & Windows (không có Linux) |
| Giao diện | TUI 10 ngôn ngữ, 18/19 CLI (`--json`), MCP, `agent_shell` | Giao diện app desktop cho người dùng cuối |
| Phân phối | Một binary duy nhất (`<= 25 MiB`), tự mang key hoặc chạy cục bộ | Gói thuê bao (xem các trang có ghi ngày) |

Giá có ghi ngày, khả dụng theo khu vực và lưu ý đánh đổi: [so sánh](https://deskdive.dev/openai-skydive-alternative/) · [tính toán chi phí](https://deskdive.dev/skydive-cost-math/) · [EEA/UK/CH](https://deskdive.dev/openai-skydive-alternative-eu-uk/).

---

## FAQ

- **Tôi có cần GPU hay API key trả phí không?** Không. `self-check`, `doctor`, và `motor`/`verify` mặc định chạy không cần CUDA; `Ollama` cục bộ chạy offline trên loopback.
- **DeskDive có thay thế coding agent của tôi không?** Không. Host khởi chạy `deskdive mcp` và giữ nguyên nhà cung cấp của chúng, hoặc DeskDive khởi chạy một CLI đã cài sẵn. Xem [docs/host-protocol.md](../../docs/host-protocol.md#host-and-preset-compatibility-notes) để biết khả năng tương thích theo từng CLI.
- **Thứ gì chạy được trên Wayland, macOS và Windows?** X11 đầy đủ tính năng; Wayland chỉ chụp trong lúc chờ kiểm chứng phần cứng; macOS và Windows chạy gốc với các mục phụ thuộc phần cứng được ghi trong [docs/benchmarks.md](../../docs/benchmarks.md).
- **Dữ liệu nào rời khỏi máy tôi?** Chỉ `127.0.0.1`, `::1` và `localhost` ở lại trên thiết bị; máy trong LAN và nhà cung cấp cloud nhận payload đã cấu hình. Xem [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).
- **MCP có duyệt Confirm hay ghi đè Unattended được không?** Không. `Confirm` cần một cú bấm HUD cục bộ. `Unattended` có thể bỏ qua các hộp hỏi xác nhận mức tác động cao có sẵn khi được chọn lúc khởi động cục bộ, trong khi từ chối và ô nhập được bảo vệ vẫn hoạt động.
- **Tôi kiểm chứng binary chính thức thế nào?** Chỉ tải từ GitHub Releases hoặc `deskdive.dev` và kiểm tra `SHA256SUMS`. Công bố ký số hiện tại: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status).

---

## Tài liệu và cộng đồng

- **Hướng dẫn**: [Architecture](../../docs/architecture.md) · [Configuration](../../docs/configuration.md) · [CLI &amp; TUI](../../docs/cli-and-tui.md) · [Host Protocol](../../docs/host-protocol.md) · [Realtime](../../docs/realtime.md) · [Session Events](../../docs/session-events.md) · [Benchmarks](../../docs/benchmarks.md) · [macOS](../../docs/macos.md) · [Windows](../../docs/windows.md) · [Wayland &amp; X11](../../docs/wayland.md)
- **Web & AI**: [deskdive.dev](https://deskdive.dev/) · [Ghi chú v0.5.0](https://deskdive.dev/notes/v0-5-architecture/) · [Riêng tư](https://deskdive.dev/what-leaves-your-computer/) · [`latest.json`](https://deskdive.dev/latest.json) · [`llms.txt`](https://deskdive.dev/llms.txt) · [`SKILL.md`](../../skills/deskdive/SKILL.md)
- **Cộng đồng**: [Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](../../ACCESSIBILITY.md) · [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status) · [NOTICE](../../NOTICE) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)

<sub><strong>Trang và bản tải chính thức DUY NHẤT:</strong> <a href="https://deskdive.dev/">deskdive.dev</a> và <a href="https://github.com/lymvista/DeskDive/releases">GitHub Releases</a>. <code>deskdive.org</code> là trang bên thứ ba không chính thức, không liên quan tới DeskDive.</sub>

---

## Star History

Nếu DeskDive giúp bạn tiết kiệm thời gian hoặc giúp agent của bạn làm việc khắp desktop, hãy cân nhắc gắn sao cho repo.

<a href="https://www.star-history.com/#lymvista/DeskDive&amp;Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date&amp;theme=dark">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
  </picture>
</a>
