# Fluxer Tauri 2.x Desktop Client

Изолированная десктопная оболочка для Fluxer на **Tauri 2.x** (вместо Electron) с фокусом на минимальное потребление памяти и CPU:

- Использует системный WebView2 (Windows) / WKWebView (macOS) / WebKit2GTK (Linux) без дублирования Chromium и Node.js.
- `tauri-plugin-single-instance` предотвращает запуск дублирующих процессов.
- Минимизация в системный трей при закрытии окна для мгновенного возврата без перезапуска WebView.
- Мост `window.electron` ([bridge/index.ts](./bridge/index.ts)) инжектится через `initialization_script` до загрузки скриптов страницы, поэтому `fluxer_app` работает без правки фронтенда.

## Получение обновлений основного проекта (`upstream`)

Изменения изолированы в `fluxer_tauri/` (и двух строках подключения в `Cargo.toml` и `pnpm-workspace.yaml`):

```bash
git fetch upstream
git rebase upstream/main
```

## Сборка и запуск

1. Собрать мост `window.electron`:
   ```bash
   pnpm --filter fluxer_tauri build:bridge
   ```
2. Запустить десктопный клиент (по умолчанию загружает `https://web.fluxer.app` с инжектом моста):
   ```bash
   cargo run -p fluxer-tauri
   ```
3. Собрать релизный бинарник / установщик:
   ```bash
   pnpm --filter fluxer_tauri build
   ```

### Локальный бандл `fluxer_app` (опционально)

Для сборки WASM-зависимостей `fluxer_app` (`libfluxwebp`) на Windows требуется `clang` с поддержкой `wasm32` (LLVM). После установки LLVM:
1. Собрать локальный рендерер: `pnpm --filter fluxer_app build:desktop`
2. В `fluxer_tauri/src-tauri/tauri.conf.json` указать `"frontendDist": "../../fluxer_app/dist"` и собрать с `--features local-renderer`.
