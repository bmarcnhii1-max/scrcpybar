# Сборка и разработка

**Требуется:** Rust (stable, cargo), Visual Studio 2022 с рабочей нагрузкой «Разработка
приложений для универсальной платформы Windows» и MSBuild, Windows 10/11 SDK, .NET 8 SDK
(для сборки C# UWP-виджета), JDK 17, Android SDK, `adb` в `PATH`.

| Компонент | Команда |
|---|---|
| Всё сразу (виджет → APK → Rust exe) | `pwsh -File .\release-rust.ps1` |
| Companion (APK) | `cd ScrcpyBar.Android && gradlew.bat assembleDebug` |
| Виджет (MSIX) | `powershell -ExecutionPolicy Bypass -File .\rebuild_and_deploy.ps1` |
| Bridge (EXE) | `cargo build --release --manifest-path rust\app\Cargo.toml` |

`release-rust.ps1` собирает виджет через MSBuild, companion через Gradle (пароли
keystore берутся из окружения: `SCRCPYBAR_KEYSTORE_PASSWORD`, `SCRCPYBAR_KEY_PASSWORD`,
`SCRCPYBAR_KEY_ALIAS`), затем Rust-мост. `build.rs` встраивает в exe виджет (MSIX + CER),
APK companion, логотип и закреплённые слова. Готовый файл:
`build\rust-release\ScrcpyBar.Bridge.exe` (его же кладут в `build\ScrcpyBar.Bridge.exe`
для локального запуска и в ассеты релиза).

Скрипт `rebuild_and_deploy.ps1` собирает виджет, регистрирует пакет и выдаёт
loopback-exemption. Готовые артефакты кладутся в `build/` — именно они и публикуются
в Releases.

**Тесты крейтов:**

```
cargo test --manifest-path rust\parsers\Cargo.toml
cargo test --manifest-path rust\lyrics\Cargo.toml
cargo test --manifest-path rust\discord\Cargo.toml
cargo test --manifest-path rust\app\Cargo.toml --bin scrcpybar-frontdoor
```

<details>
<summary><b>Структура репозитория</b></summary>

```
ScrcpyBar.Android/         Kotlin-приложение на телефоне (com.scrcpybar.companion)
ScrcpyBar.Widget/          виджет Xbox Game Bar (C# UWP XAML)
rust/
  app/                     точка входа моста (scrcpybar-frontdoor): HTTP-API, трей,
                           setup, дашборд, встраивание payload
  adb/                     работа с adb и companion (USB-туннель, обложки, управление)
  discord/                 Discord Rich Presence (IPC, presence, обложки)
  lyrics/                  провайдеры слов, backoff, кеши, перевод
  parsers/                 парсеры LRC/TTML/MediaSession и утилиты
  smtc/                    публикация сессии в Windows SMTC
blood/                     PoC на языке Blood (эксперимент, не в релизе)
build/                     готовые артефакты релиза и локальный запуск
docs/                      документация
```

**Скрипты:**

| Файл | Назначение |
|---|---|
| `release-rust.ps1` | Полная сборка релиза: виджет → APK → Rust exe (`build\rust-release`). |
| `rebuild_and_deploy.ps1` / `.bat` | Пересборка виджета + регистрация + loopback-exemption. |
| `verify.ps1` | Сквозная проверка: companion → Bridge → HTTP-API → SMTC → виджет. Флаг `-Transport` добавляет нажатия кнопок. |
| `check_smtc_sessions.ps1` | Диагностика: все SMTC-сессии системы, метаданные, обложка. |
| `check_widget_log.ps1` | Лог событий указателя виджета. |
| `check_lyrics_flow.ps1` | Прогон сценария слов песни как в виджете. |
| `start_bridge.bat` | Запуск Bridge в консоли. |
| `start_bridge_lan.bat` | Запуск LAN-режима (правило фаервола TCP 39281 + `--lan --console`). |
| `build\install-widget.ps1` | Ручная установка виджета из MSIX + сертификат + loopback-exemption. |

**HTTP-API Bridge** (`127.0.0.1:39281`; в LAN-режиме — с токеном):

| Метод | Путь | Описание |
|---|---|---|
| `GET` | `/api/track` | Трек, позиция, длительность, обложка |
| `GET` | `/api/cover` | Обложка (JPEG/PNG) |
| `GET` | `/api/lyrics[?lang=ru\|en\|uk]` | Слова песни (`linesText` — `timeMs<TAB>текст`, `version` — метка версии вида `(Clean)`, `source` — `lrc.red` / `better-lyrics` / `lrcmux` / `synclrc` / `lrclib` / `файл`, провайдеры опрашиваются в случайном порядке; `lang` включает перевод) |
| `GET` · `POST` | `/api/discord[?enabled=true\|false]` | Статус / переключатель Discord Rich Presence |
| `POST` | `/api/play-pause` | Пауза / воспроизведение |
| `POST` | `/api/next` · `/api/prev` | Следующий / предыдущий трек |
| `POST` | `/api/seek?seconds=±N` | Перемотка относительно (шаг ±300 с) |
| `POST` | `/api/seek-position?positionMs=&durationMs=` | Точная перемотка |
| `POST` | `/api/rewind` · `/api/fast-forward` | Короткая перемотка ±5 с |
| `POST` | `/api/vol-up` · `/api/vol-down` · `/api/volume?level=N` | Громкость |
| `POST` | `/api/like?value=true\|false` | Лайк/анлайк (без value — тоггл по текущему состоянию) |
| `GET` | `/` | Веб-пульт (в LAN-режиме нужен токен) |

**Источники караоке-слов:** `lrc.red` (TTML/LRC по ISRC), `better-lyrics` (TTML, фоллбэк
Kugou LRC), `lrcmux` (пословный JSON), `synclrc` (караоке-LRC), `lrclib` (синхронный LRC
и обычный текст). Плюс встроенные/закреплённые файлы и `pins.json` (название → ISRC).
Перевод — Google Translate, для русского фоллбэк MyMemory.

**Флаги Bridge:** `--console` (логи в консоль), `--lan` (LAN-пульт с токеном),
`--setup` / `--setup-widget` / `--setup-companion` / `--setup-status` (первоначальная
настройка в консоли).

</details>