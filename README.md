# Fluxer Tauri

Легковесный десктопный клиент на базе **Tauri 2.x** вместо Electron для общения в текстовых и голосовых каналах, стриминга экрана и работы с сообществами.

<p align="center">
  <img src="https://fluxer.app/static/img/screenshots-desktop-readme-1920w.9f7c8fdb2760d49b.png" alt="Приложение на ПК и телефоне" width="640">
</p>

## Особенности сборки

- **Низкое потребление ОЗУ и CPU** — использует системный движок **WebView2** (Windows) / **WebKit2GTK** (Linux) вместо отдельного встроенного Chromium и Node.js.
- **Выгрузка памяти в фоне** — при сворачивании в системный трей рендеринг WebView2 приостанавливается, а кэши очищаются.
- **Портативная версия в 1 файл** — одиночный `portable.exe` для Windows и `AppImage` для Linux, не требуют установки и внешних `.dll`.
- **Аппаратный захват экрана и звука** — Windows.Graphics.Capture + Direct3D 11 (`NV12`) с автообрезкой чёрных полос и нативный захват звука через WASAPI Process Loopback (звук конкретного окна или системный звук с исключением самого клиента).
- **Обновления через GitHub Releases** — встроенное автообновление с проверкой контрольных сумм `SHA-256` и переключением каналов **Стабильный (`Release`)** / **Тестовый (`Dev`)** в меню иконки в системном трее.
- **Поддержка широкоформатных мониторов** — автоматическое расширение контейнеров стрима для экранов `21:9` и `32:9`.

## Скачать

Актуальные сборки публикуются в [GitHub Releases](https://github.com/ToliBam/Fluxer/releases/latest) (стабильный канал **`release`**) и в разделе [всех релизов](https://github.com/ToliBam/Fluxer/releases) (включая тестовые **`-dev`** сборки из ветки **`dev`**).

| Windows | Linux |
| --- | --- |
| [Installer (x64)](https://github.com/ToliBam/Fluxer/releases/latest) | [Portable AppImage (x64)](https://github.com/ToliBam/Fluxer/releases/latest) |
| [Portable (x64)](https://github.com/ToliBam/Fluxer/releases/latest) | [deb (x64)](https://github.com/ToliBam/Fluxer/releases/latest) |
| | [rpm (x64)](https://github.com/ToliBam/Fluxer/releases/latest) |

> **Портативный режим (Windows):** если рядом с `Fluxer_*_windows_x64_portable.exe` создать папку `fluxer-data/`, настройки и хранилище (`store.json`) будут сохраняться прямо в неё. Без этой папки используется стандартный `%APPDATA%\app.fluxer.tauri`.
>
> **Контрольные суммы:** к каждому релизу прикрепляется файл `SHA256SUMS.txt`.

## Сборка из исходников

Подробные правила работы с ветками (`dev` / `release`), форматом коммитов, автоверсионированием и тестированием находятся в [AGENTS.md](./AGENTS.md) и [fluxer_tauri/README.md](./fluxer_tauri/README.md).

```bash
# Сборка фронтенда (один раз или после обновления)
pnpm --filter fluxer_tauri build:renderer

# Сборка моста window.electron
pnpm --filter fluxer_tauri build:bridge

# Релизная сборка установщиков и портативного 1-exe (Windows)
fluxer_tauri\build-release.bat
```

## Лицензия и уведомления

Этот репозиторий является модифицированным форком проекта [`fluxerapp/fluxer`](https://github.com/fluxerapp/fluxer).

- Исходный код (включая все изменения форка) распространяется по лицензии **[AGPL-3.0-or-later](./LICENSE)**.
- Графические материалы оригинального проекта распространяются по лицензии **[CC BY-SA 4.0](./fluxer_static/LICENSE)**.
- Лицензии сторонних компонентов перечислены в [THIRD_PARTY_LICENSES.md](./fluxer_static/THIRD_PARTY_LICENSES.md).
