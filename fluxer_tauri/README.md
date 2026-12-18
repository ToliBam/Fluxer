# Fluxer Tauri 2.x Desktop Client

Изолированная десктопная оболочка для Fluxer на **Tauri 2.x** (вместо Electron) с фокусом на минимальное потребление памяти и CPU:

- Использует системный WebView2 (Windows) / WKWebView (macOS) / WebKit2GTK (Linux) без дублирования Chromium и Node.js.
- `tauri-plugin-single-instance` предотвращает запуск дублирующих процессов.
- Минимизация в системный трей с выгрузкой памяти WebView2 в фоне.
- Мост `window.electron` ([bridge/index.ts](./bridge/index.ts)) инжектится через `initialization_script`, поэтому `fluxer_app` работает без модификации фронтенда.
- Аппаратный захват экрана/окон (Windows.Graphics.Capture + D3D11 NV12) и звука (WASAPI Process Loopback).
- Встроенное самообновление через **GitHub Releases** с поддержкой каналов **Стабильный (`release`)** и **Тестовый (`dev`)**, включая обновление портативной версии (`1 exe`) «на месте».

> Полные правила оформления коммитов, работы с ветками `dev` / `release`, автоверсионирования и чек-лист тестирования описаны в [../AGENTS.md](../AGENTS.md).

## Ветки и релизы (GitHub Actions CI)

- **`dev`** — ветка разработки. Каждый пуш проверяет формат коммитов, автоматически вычисляет SemVer (`feat` → minor, `fix` → patch, `!:` → major), формирует Changelog и выпускает **GitHub Pre-release** `tauri-vX.Y.Z-dev.<N>`.
- **`release`** — стабильная ветка. Обновляется через Pull Request из `dev` → `release` и выпускает финальный **GitHub Release** `tauri-vX.Y.Z` без меток.
- В каждом релизе собираются как установщики (`.exe`, `.msi`, `.deb`, `.rpm`), так и **портативные однофайловые сборки**:
  - Windows: `Fluxer_<version>_windows_x64_portable.exe` (`1 exe`)
  - Linux: `Fluxer_<version>_linux_amd64_portable.AppImage` (`1 файл`)

## Локальная сборка и запуск

1. Собрать фронтенд `fluxer_app` (один раз или после обновления `upstream`):
   ```bash
   pnpm --filter fluxer_tauri build:renderer
   ```
2. Собрать мост `window.electron`:
   ```bash
   pnpm --filter fluxer_tauri build:bridge
   ```
3. Запустить в режиме разработки:
   ```bash
   fluxer_tauri\run-dev.bat
   ```
4. Собрать релизные установщики и портативный `1-exe`:
   ```bash
   fluxer_tauri\build-release.bat
   ```
