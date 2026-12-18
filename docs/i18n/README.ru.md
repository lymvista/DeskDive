<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="320">
</picture>

# DeskDive

**~17 MB нативная альтернатива OpenAI Skydive на Rust с открытым исходным кодом. Клики по локальному рабочему столу за миллисекунды с любой моделью.**

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="./README.ja.md">日本語</a> |
  <a href="./README.ko.md">한국어</a> |
  <a href="./README.es.md">Español</a> |
  <a href="./README.pt-BR.md">Português</a> |
  Русский
</p>

<p>
  <a href="#загрузка">Загрузка</a> ·
  <a href="#быстрый-старт">Быстрый старт</a> ·
  <a href="#модели-и-стоимость">Модели и стоимость</a> ·
  <a href="#deskdive-из-coding-агентов-mcp">MCP</a> ·
  <a href="#безопасность">Безопасность</a> ·
  <a href="#бенчмарки">Бенчмарки</a> ·
  <a href="#faq">FAQ</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/discussions">Discussions</a> ·
  <a href="../../CONTRIBUTING.md">Contributing</a> ·
  <a href="../../GOVERNANCE.md">Governance</a> ·
  <a href="../../SECURITY.md">Security</a> ·
  <a href="https://lymvista.github.io/DeskDive/">Website</a> ·
  <a href="https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/">Engineering Notes</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.3.0"><img alt="Release v0.3.0" src="https://img.shields.io/badge/release-v0.3.0-D94E28?style=flat-square"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-~17%20MB%20binary-111214?style=flat-square">
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/deskdive/SKILL.md"><img alt="MCP stdio server" src="https://img.shields.io/badge/MCP-stdio%20server-111214?style=flat-square"></a>
</p>

<img alt="DeskDive live capture driving Google Chrome and Excalidraw" src="../../assets/deskdive-demo.gif" width="880">

<sub>Захват X11 в реальном времени управляет Google Chrome + Excalidraw: HUD исключён из кадров захвата, явный гейт `Confirm action?` на сбросе холста, подтверждение Stop за `10.74 ms` и Cancel за `15.89 ms`.</sub>

</div>

DeskDive компилируется в один **~17 MB** нативный Rust-бинарный файл без Electron или Chromium. Локальные операции с рабочим столом выполняются за миллисекунды: захват экрана 1080p **менее 6 мс** (`5.74 ms` p50), клики и аварийная остановка **10–15 мс** (`10.74 ms`), полные циклы управления рабочим столом **49 мс/шаг (~20 действий/сек)**, и **менее 25 мс/шаг (~40 шагов/сек)** локальное управление курсором на GPU с `Dexter-1-0.8B` на RTX 4090.

Подключите **любую модель** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, локальные GPU-воркеры или любой OpenAI-совместимый API), или подключите `deskdive mcp` напрямую к Claude Code, Codex, Cursor или OpenCode. Типичные повседневные задачи:

- Голосом или текстом попросить осмотреть открытое окно, резюмировать ошибку UI или заполнить форму в десктопных приложениях.
- Направить coding-агента на живой браузер через MCP, чтобы воспроизвести баг вёрстки, применить исправление и проверить результат.
- Работать полностью офлайн с локальным `Ollama` + локальным Whisper STT (`openai-transcribe`), чтобы кадры экрана и аудио не покидали машину.
- Физически вмешаться мышью или клавиатурой в любой момент для паузы, или заблокировать деструктивные клики за локальной кнопкой `Confirm`.

---

## Загрузка

### Пусть coding-агент установит и настроит

Вставьте это в Claude Code, Codex, Cursor или OpenCode (или установите скил напрямую через `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive doctor --json`, and add the `deskdive` stdio entry from `deskdive mcp --print-config` without modifying existing providers or environment variables.
```

### Установка напрямую или скачивание бинарника

```sh
# Linux или macOS
curl -fsSL https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.sh | sh

# Из исходников (Rust 1.89+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/lymvista/DeskDive/main/scripts/install.ps1 | iex
```

Прямые загрузки [релиза `v0.3.0`](https://github.com/lymvista/DeskDive/releases/tag/v0.3.0) ([`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/SHA256SUMS)):

| Платформа | Прямая загрузка | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.3.0/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Первый запуск на Windows**: бинарники ещё не подписаны Authenticode. Проверьте архив по `SHA256SUMS`, если хотите, и нажмите **More info -> Run anyway**, если спросит SmartScreen.
- **Настройка macOS**: см. [docs/macos.md](../../docs/macos.md) — Gatekeeper (`xattr -d com.apple.quarantine`), разрешения Screen Recording + Accessibility, размещение под вырезом и детали `ScreenCaptureKit` для macOS 14+.
- **Linux X11 / Wayland**: тестировался преимущественно на X11; Wayland-десктопы с XWayland работают автоматически, а захват `--features wayland` описан в [docs/wayland.md](../../docs/wayland.md) (бинарники Linux x86_64 `v0.3.0` собраны на Ubuntu 24.04 для совместимости с `GLIBC 2.39`).

---

## Быстрый старт

### Попробуйте без API-ключей

Проверьте готовность дисплея/аудио, выведите локальный MCP-конфиг и запустите бенчмарк захвата без аккаунтов и ключей:

```sh
deskdive doctor --json
deskdive mcp --print-config
deskdive bench --output runs/local --json
```

### Подключите модель и запустите

1. Сохраните API-ключи локально вне git (пропустите, если используете локальный `Ollama` + [`deskdive.example.toml`](../../deskdive.example.toml)):

   ```sh
   mkdir -p ~/.config/deskdive && chmod 700 ~/.config/deskdive
   printf 'GEMINI_API_KEY=...\nDEEPSEEK_API_KEY=...\n' > ~/.config/deskdive/env
   chmod 600 ~/.config/deskdive/env
   ```

2. Запустите интерактивную сессию:

   ```sh
   # Голосовая сессия + экран (использует Gemini 4 Live при установленном GEMINI_API_KEY)
   deskdive run

   # Текстовая сессия без микрофона (предпочитает DeepSeek при установленном DEEPSEEK_API_KEY)
   deskdive run --text-only --prompt "Describe the active window."

   # Явная TOML-маршрутизация (Ollama, DeepSeek fast/reason, локальные GPU-воркеры или маршрутизатор)
   deskdive run --config deskdive.example.toml
   ```

---

## Модели и стоимость

Поведенческий рантайм DeskDive по умолчанию (`motor = "direct"`, `verify = "os"`) имеет **нулевую зависимость от CUDA** и работает на AMD GPU, Apple Silicon, встроенной графике Intel и машинах только с CPU. Локальные PyTorch-воркеры в `engine/` строго опциональны.

| Сценарий | Рекомендуемая конфигурация | Стоимость vs. Skydive (`$100–$500/мес`) | Требуемая переменная / конфиг |
| --- | --- | --- | --- |
| **Бесплатно и полностью офлайн** | Локальный `Ollama` + локальный Whisper (`openai-transcribe`) + `direct` / `os` | **$0** (работает на вашем железе; CUDA не нужна) | Укажите `[profiles.*]` в [`deskdive.example.toml`](../../deskdive.example.toml) на `127.0.0.1` (ключ не нужен на localhost) |
| **Недорогой повседневный** | `DeepSeek` (`deepseek-chat` fast или low reasoning) + `direct` / `os` | **Копейки в час** типичного использования токенов (оплата по использованию) | `DEEPSEEK_API_KEY` |
| **Голосовое + экранное время реального времени** | `Gemini 4 Live` (`models/gemini-4-live`) + `passthrough` | **Поминутная оплата API** пока активна live-сессия | `GEMINI_API_KEY` |
| **Высокочастотный локальный GPU** | `Dexter-1-0.8B` (`24.83 ms` курсор) + `VLX-Decide-1.0-2B` | **$0** API-сборов (`~3.1 GiB` / `~5.7 GiB` VRAM) | Опционально [`engine/dexter`](../../engine/dexter) и [`engine/vlx`](../../engine/vlx) (`OPENAI_API_KEY` / `DESKDIVE_ROUTER_KEY` для облачных планировщиков) |

---

## DeskDive из coding-агентов (MCP)

`deskdive mcp` предоставляет наблюдение за рабочим столом, действия с гейтом и оверлеи через newline-delimited JSON-RPC на `stdin`/`stdout` (передайте `deskdive mcp --headless`, чтобы сохранить инструменты рабочего стола без отрисовки HUD-пилюли). Запустите `deskdive mcp --print-config`, чтобы получить канонический путь к бинарнику:

- **OpenCode**: вставьте блок `mcp.servers.deskdive`, выведенный `deskdive mcp --print-config`.
- **Claude Code (`.mcp.json`) / Cursor (`.cursor/mcp.json`)**:
  ```json
  { "mcpServers": { "deskdive": { "command": "/abs/path/to/deskdive", "args": ["mcp"] } } }
  ```
- **Codex (`~/.codex/config.toml`)**:
  ```toml
  [mcp_servers.deskdive]
  command = "/abs/path/to/deskdive"
  args = ["mcp"]
  ```

| MCP-инструмент | Назначение |
| --- | --- |
| `desktop_observe` | Захват PNG-скриншота без HUD и геометрия дисплея (`monitor_id`, `max_size` — опционально). |
| `desktop_act` | Отправка одного действия курсора/клавиши/ожидания или семантического обновления (`envelope` отскает устаревшие координаты; деструктивные клики паузойятся на `Confirm`). |
| `overlay_annotate` | Рисование временных кликабельных подсветок (`circle`, `box`, `arrow`, `label`) или очистка холста пустым списком. |
| `session_status` | Чтение текущего состояния управления (`Active`, `Paused`, `Reviewing` и т.д.) и счётчиков ревизий. |
| `session_resume` | Явное возобновление приостановленной или остановленной сессии. |
| `session_stop` | Остановка автоматизации, освобождение зажатых клавиш/кнопок и немедленный сброс ожидающего аудио. |

---

## Безопасность и что покидает ваш компьютер

- **Физическое перехватывание**: перемещение физической мыши за мёртвую зону или нажатие любой клавиши немедленно ставит автоматизацию на паузу.
- **Мгновенный kill switch**: двойное нажатие `Escape` или клик `Stop` на HUD останавливает сессию и освобождает зажатые инпуты (`10.74 ms` замерено).
- **Локальный замок `Confirm`**: деструктивные клики замораживаются в `Reviewing`, пока вы физически не нажмёте `Confirm` на локальном оверлее рабочего стола; MCP-вызовы и синтетические инпуты не могут обойти его.
- **Исключение HUD**: плавающий оверлей исключён из кадров скриншотов самого DeskDive.

| Режим | Что покидает компьютер | Куда отправляется | Когда |
| --- | --- | --- | --- |
| `deskdive doctor` / `bench` (локально) | Ничего | Только локальная машина | Локальные проверки (`doctor` только TCP-пробует настроенные хосты моделей) |
| Локальный `Ollama` + Whisper + `os` | Ничего | `127.0.0.1` / LAN-эндпоинт, который вы настроите | Только во время активных команд |
| Облачный turn-based (`DeepSeek` / OpenAI-compat) | Скриншоты без HUD + текстовые промпты/история | Настроенный API-эндпоинт | Один раз за ход при отправке команды |
| Живое аудио + экран (`Gemini 4 Live`) | PCM-аудио микрофона + периодические скриншоты | Google Gemini Live API | Непрерывно пока live-сессия активна |

> [!IMPORTANT]
> При работе **Gemini Live** аудио микрофона и периодические скриншоты транслируются непрерывно, пока сессия активна. Закройте чувствительные окна заранее и нажмите `Escape` дважды или кликните `Stop`, чтобы мгновенно прервать захват и аудио. Конфигурации с локальным `Ollama` + Whisper не отправляют ни кадров, ни аудио за пределы устройства.

---

## Как работает DeskDive

![DeskDive four-step capture, planner/router, safety gate, and local executor loop](../../assets/deskdive-how-it-works.png)

Традиционные циклы скриншотов простаивают между кликами из-за облачных round-trip. DeskDive оставляет планирование сменным в [`deskdive.example.toml`](../../deskdive.example.toml), выполняя захват, проверку фокуса окон ОС и гейтинг безопасности локально на Rust.

---

## DeskDive vs OpenAI Skydive

![DeskDive compared with OpenAI Skydive](../../assets/deskdive-benchmarks.png)

*Сравнение проверено по состоянию на декабрь 2026.*

| Измерение | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| **Лицензия** | `MIT OR Apache-2.0` | Проприетарная |
| **Модели** | **Любая модель** (`DeepSeek`, `Gemini 4 Live`, `Ollama`, OpenAI-совместимые API, опциональные CUDA `Dexter` / `VLX`) | Только модели OpenAI |
| **Платформы** | Linux (X11 протестирован; Wayland за feature-gate), Windows и macOS | Только десктопное приложение ChatGPT для macOS |
| **Стоимость и лимиты** | Один **~17 MB** бинарник; $0 локально или свои API-ключи | ChatGPT Pro (`$100–$500/мес`) или Business Premium (`$125/мес`); недельный лимит; личный Pro недоступен в EEA/UK/Швейцарии |
| **MCP и скриптинг** | Нативный `deskdive mcp` stdio JSON-RPC сервер + `doctor --json` + `bench --json` | Потребительский десктопный UI |
| **Контроль безопасности** | Физический перехват мыши/клавиатуры, двойной `Escape` / `Stop` (`10.74 ms`), локальный `Confirm` недоступен через MCP | Управляется внутри десктопного приложения ChatGPT |

---

## Бенчмарки

Замерено с помощью `deskdive bench --output runs/...` и захватов реального рабочего стола на **Intel Core i9-14900KF (24c/32t) + NVIDIA RTX 4090 (24 GiB VRAM)** под Linux X11 (`kernel 5.15.0-204-generic`, драйвер `615.71.09`).

| Измерение | Условие | Результат |
| --- | --- | --- |
| Размер релизного бинарника (`v0.3.0` Linux x86_64) | Релизный ELF (`deskdive-x86_64-unknown-linux-gnu`) | **17,913,624 байт (17.1 MiB)** |
| Захват экрана `1920x1080` в реальном времени (`MIT-SHM`) | Живой X11-десктоп (`n = 20`) | **5.74 ms p50** / 8.71 ms p95 |
| Предикат фокуса окна ОС (`FocusChanged`) | Активный X11-дисплей (`n = 19`) | **2.3 us p50** (`0.0023 ms`) |
| Изолированный цикл управления `os_gui_20` | `1280x720` Xvfb (`n = 20`) | **49.32 ms p50** (~20 действий/сек) / 78.09 ms p95 |
| Реальный Chrome + Excalidraw, подтверждение HUD `Stop` | `1440x900`, 30 fps живое демо (`284` кадра) | **10.74 ms** (подтверждение `Cancel`: **15.89 ms**) |
| `SteelmanLabs/Dexter-1-0.8B` (`engine/dexter`) | RTX 4090 (`3,082 MiB` пиковая VRAM) | Холодный RTT **40.97 ms** -> парный кэш **24.83 ms** (**-39.4%**, ~40 шагов/сек); тёплое рукопожатие **41.79 ms** |
| `omlab/VLX-Decide-1.0-2B` (`engine/vlx`) | RTX 4090 (`5,700 MiB` пиковая VRAM) | **403.71 ms p50** (`12/12` вердиктов точны при проверках закрытых диалогов и неизменного UI) |
| `deepseek-chat` (`fast` / `reason` low thinking) | API-сессия (`n = 5`) | **1,358.83 ms p50** TTFT (fast) / **1,489.22 ms p50** TTFT (`thinking=true`, `low`) |
| `models/gemini-4-live` (16 kHz вход / 24 kHz выход) | Живой двусторонний WebSocket | Текстовый промпт: настройка `1,622.71 ms`, первое аудио `2,426.12 ms`; аудио-промпт: настройка `1,281.46 ms`, первое аудио `2,983.55 ms` |

---

## Дорожная карта и заметки об архитектуре

`v0.3.0` поставляет локальные исправления взаимодействия и платформы на каждом уровне: плавное перемещение курсора, нативное декодирование Holo `norm1000`, `engine/grounder/serve.py --device`, исключение HUD из composited-захвата X11 (без мерцания), 5-ступенчатый анимированный HUD с эффектами матового стекла и `--hud-scale`, переработанная обработка `SpeechOnset` для микрофонов Windows-ноутбуков, motor-aware Brain-схемы с ранним завершением хода и коалесингом Gemini Live, `ScreenCaptureKit` для macOS 14+, темп Win32 Unicode-набора, `mcp --headless`, адаптер `openai-responses` и релизные сборки Linux x86_64 на Ubuntu 24.04 (`GLIBC 2.39`).

Далее прототипируются способы снижения задержки turn-based HTTP-скриншотов (ROI-дельты области клика, ограничение активным монитором, персистентные KV-cache-дружественные визуальные раскладки для локальных движков вроде Ollama, llama.cpp и vLLM, плюс лёгкое состояние ОС рядом с пикселями), сохранение физического перехвата и локального `Confirm` без изменений при снижении трения подтверждения и добавлении настраиваемого темпа, а также развитие нативной поддержки Wayland, macOS и Windows с контрибьюторами. Читайте [заметки v0.3.0 и протокола](https://lymvista.github.io/DeskDive/notes/v0-3-and-protocol/) (6 языков) или делитесь бенчмарками в [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions).

---

## FAQ

**Нужен ли DeskDive NVIDIA GPU или CUDA?**
Нет. Выполнение курсора по умолчанию (`motor = "direct"`) и верификация (`verify = "os"`) работают без CUDA на AMD GPU, Apple Silicon или машинах только с CPU, используя DeepSeek, Gemini или Ollama. CUDA (`--device cuda:0`) нужна только если вы запускаете опциональные Python-воркеры в `engine/dexter` или `engine/vlx`.

**Нужны ли DeskDive macOS или подписка ChatGPT Pro?**
Нет. DeskDive поставляет автономные сборки для Linux, Windows и macOS и работает с локальными моделями или тем API-ключом, который вы настроите в `~/.config/deskdive/env` или TOML.

**Где живут руководства по платформам и документы для контрибьюторов?**
- Руководства по платформам: [гайд по macOS](../../docs/macos.md) · [гайд по Linux Wayland и X11](../../docs/wayland.md) · [Веб-сайт](https://lymvista.github.io/DeskDive/) · [Индекс для AI-краулеров `llms.txt`](../../llms.txt)
- Сообщество и управление: [GitHub Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [SECURITY.md](../../SECURITY.md) · [Политика подписи кода](../../SECURITY.md#code-signing-policy)
- Авторы и лицензия: [NOTICE](../../NOTICE) · [THIRD_PARTY_LICENSES/](../../THIRD_PARTY_LICENSES) · [`MIT`](../../LICENSE-MIT) или [`Apache-2.0`](../../LICENSE-APACHE)
