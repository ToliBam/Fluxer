# AGENTS.md — Инструкция для ИИ-агентов и разработчиков (Fluxer Tauri Fork)

Этот документ задаёт обязательные правила работы с репозиторием **`ToliBam/Fluxer`** для всех ИИ-агентов (Antigravity, Claude Code, Cursor, Codex, Gemini CLI и др.) и контрибьюторов.

---

## 1. Архитектура репозитория и изоляция от `upstream`

Репозиторий является форком `fluxerapp/fluxer` с собственным легковесным десктопным клиентом на **Tauri 2.x**:

- **Весь код Tauri-клиента изолирован в `fluxer_tauri/`** (и CI-воркфлоу `.github/workflows/release-tauri.yaml`, `.github/workflows/validate-commits.yaml`).
- **НЕ модифицируй файлы внутри `fluxer_app/` и `fluxer_desktop/`** без прямого требования пользователя. Любую адаптацию десктопного API делай в мосте `fluxer_tauri/bridge/index.ts` или на стороне Rust в `fluxer_tauri/src-tauri/src/`. Это гарантирует бесконфликтное получение обновлений из `upstream/main`.
- После любых изменений в `fluxer_tauri/bridge/index.ts` обязательно пересобирай мост (`pnpm --filter fluxer_tauri build:bridge`), так как `lib.rs` встраивает `dist/bridge.js` на этапе компиляции через `include_str!`.

---

## 2. Модель веток (`dev` и `release`) — что и куда пушить

В проекте используются две основные рабочие ветки релиза и ветка синхронизации с оригиналом:

| Ветка | Назначение | Что выпускает GitHub Actions CI |
|---|---|---|
| **`dev`** | Основная ветка разработки и тестирования | Автоматически собирает и публикует **GitHub Pre-release** с меткой `-dev.<N>` (например, `tauri-v0.2.0-dev.15`) для канала **Тестовый (Dev)** |
| **`release`** | Стабильная релизная ветка | Автоматически собирает и публикует финальный **GitHub Release** без пометок (например, `tauri-v0.2.0`, `latest`) для канала **Стабильный (Release)** |
| **`main`** | Зеркало `upstream/main` (`fluxerapp/fluxer`) | Не используется для прямой разработки Tauri-клиента |

### Правила работы с ветками для агентов:
1. **Вся текущая разработка, фичи и багфиксы идут в ветку `dev`** (напрямую в `dev` или через короткоживущие ветки `feat/<name>`, `fix/<name>` с PR в `dev`).
2. **ЗАПРЕЩЕНО пушить непроверенный код напрямую в `release`**. Обновление `release` выполняется **только через Pull Request (Merge Request) из `dev` в `release`** после проверки тестовой `-dev` сборки.
3. **Синхронизация с оригинальным проектом (`upstream`)**:
   - Автоматически выполняется воркфлоу `.github/workflows/sync-upstream.yaml` (ежедневно в `04:00 UTC` или вручную через **Actions → Sync Upstream into dev**): обновляет `main`, сливает `upstream/main` в `dev` **с сохранением наших `README.md` и `.github/`**, и помечает коммит `chore(sync): merge upstream/main [skip ci]`, чтобы CI-сборка `Release Tauri Desktop` **не** запускалась на синхронизационные коммиты (только на пуши разработчиков).
   - Вручную (используй `merge`, а не `rebase`, чтобы не переписывать историю запушенных веток с тегами):
     ```bash
     git fetch upstream
     git checkout dev
     git merge upstream/main
     ```

---

## 3. Оформление коммитов, автоверсионирование и Changelog

Каждый коммит и заголовок Pull Request **обязан** строго соответствовать формату **Conventional Commits**. Проверка выполняется автоматически локальным хуком `.githooks/commit-msg` и в GitHub Actions (`.github/workflows/validate-commits.yaml`) при каждом `push` и `pull_request`.

### Формат заголовка коммита
```text
<type>(<scope>): <краткое описание на английском, до 100 символов>
```
Для необратимых (ломающих обратную совместимость) изменений добавляется `!` перед двоеточием (или блок `BREAKING CHANGE: ...` в теле коммита):
```text
<type>(<scope>)!: <описание необратимого изменения>
```

### Допустимые типы (`<type>`) и их влияние на версию (SemVer `MAJOR.MINOR.PATCH`)

Скрипт `fluxer_tauri/scripts/release-version.mjs` анализирует все коммиты с момента последнего стабильного тега `tauri-vX.Y.Z`, формирует **Changelog** по категориям и автоматически повышает версию:

| Тип коммита | Повышение версии | Категория в Changelog | Когда использовать |
|---|---|---|---|
| `<type>(scope)!:` или `BREAKING CHANGE:` | **MAJOR** (`X.0.0`) | ⚠️ Breaking Changes | Необратимые изменения API, хранилища, конфигурации |
| `feat` | **MINOR** (`0.X.0`) | ✨ Features | Новый функционал для пользователя или приложения |
| `fix` | **PATCH** (`0.0.X`) | 🐛 Bug Fixes | Исправление ошибок |
| `perf` | **PATCH** (`0.0.X`) | ⚡ Performance & Refactoring | Оптимизация памяти, CPU, FPS, сети |
| `refactor` | **PATCH** (`0.0.X`) | ⚡ Performance & Refactoring | Рефакторинг без изменения внешнего поведения |
| `ci`, `build`, `docs`, `test`, `style`, `chore` | **PATCH** (`0.0.X`) | 🔧 Build & Chores | CI/CD, сборка, документация, тесты, обслуживание |

**Рекомендуемые `<scope>`**: `tauri`, `updater`, `capture`, `audio`, `bridge`, `ci`, `docs`.

**Примеры правильных коммитов:**
- `feat(updater): add GitHub Releases self-updater with stable and dev channels`
- `fix(ci): exclude linuxdeploy helper binaries from Linux release assets`
- `perf(capture): use double-buffered NV12 staging textures in WGC loop`
- `feat(tauri)!: migrate local store schema to v2`

**Примеры НЕПРАВИЛЬНЫХ коммитов (будут отклонены CI):**
- `update ci` *(нет типа и двоеточия)*
- `Added portable build` *(нет типа `feat:`)*
- `FEAT(tauri): test` *(тип должен быть в нижнем регистре)*

---

## 4. Артефакты сборки и автообновление приложения

### Портативные (1-exe) и установочные сборки
Воркфлоу `.github/workflows/release-tauri.yaml` собирает и прикрепляет к каждому **GitHub Release** (+ `SHA256SUMS.txt`):
- **Windows**:
  - `Fluxer_<version>_windows_x64_portable.exe` — **портативная версия в 1 `.exe` файл** (включает фронтенд `fluxer_app/dist`, мост `bridge.js`, иконки и статически слинкованный загрузчик WebView2, не требует установки и внешних `.dll`).
  - `Fluxer_<version>_x64-setup.exe` (NSIS установщик) и `Fluxer_<version>_x64_en-US.msi` (MSI для стабильных релизов).
- **Linux**:
  - `Fluxer_<version>_linux_amd64_portable.AppImage` — **портативная версия в 1 исполняемый файл**.
  - `.deb` и `.rpm` пакеты.

> Для портативной версии на Windows: если рядом с `.exe` создать папку `fluxer-data/`, локальное хранилище `store.json` будет сохраняться прямо в неё (режим USB-флешки); без неё используется стандартный `%APPDATA%\app.fluxer.tauri`, чтобы одиночный `.exe` не создавал лишних папок на рабочем столе.

### Обновление через GitHub Releases внутри программы
Модуль `fluxer_tauri/src-tauri/src/updater.rs` проверяет релизы напрямую через GitHub Releases API репозитория (`ToliBam/Fluxer`) и поддерживает два канала (переключаются в меню иконки в системном трее **«Канал обновлений» / «Update Channel»** или через `window.electron.setUpdateChannel('stable' | 'dev')`):
- **`stable` (Стабильный / Release)** — видит только финальные релизы из ветки `release` (`prerelease: false`).
- **`dev` (Тестовый / Dev)** — видит как тестовые пре-релизы `-dev.<N>` из ветки `dev`, так и более новые стабильные релизы.
- При нажатии **«Update now»** приложение скачивает подходящий под режим установки артефакт (портативный `.exe`, `*-setup.exe` или `.AppImage`), проверяет контрольную сумму **SHA-256** по `SHA256SUMS.txt`, заменяет исполняемый файл и перезапускается.

---

## 5. Как тестировать перед коммитом и пушем (Чек-лист для агента)

Перед каждым коммитом и отправкой в `dev` (или открытием PR в `release`) ИИ-агент **обязан** выполнить следующие проверки и убедиться, что все команды завершились с кодом `0`:

```bash
# 1. Установить локальный git-хук проверки коммитов (один раз после клонирования)
node fluxer_tauri/scripts/install-hooks.mjs

# 2. Собрать JS-мост window.electron -> fluxer_tauri/dist/bridge.js
pnpm --filter fluxer_tauri build:bridge

# 3. Проверить компиляцию Rust без ошибок и предупреждений
cargo check -p fluxer-tauri

# 4. Запустить модульные тесты Rust (SemVer, каналы обновлений, выбор portable-ассетов, SHA-256)
cargo test -p fluxer-tauri

# 5. Проверить расчёт следующей версии и генерацию Changelog
node fluxer_tauri/scripts/release-version.mjs --channel dev
node fluxer_tauri/scripts/release-version.mjs --channel release

# 6. После создания коммита — убедиться, что сообщение коммита проходит валидатор
node fluxer_tauri/scripts/validate-commits.mjs
```

### Полная локальная сборка (при наличии собранного `fluxer_app/dist`)
- Если `fluxer_app/dist` ещё не собран:
  ```bash
  pnpm --filter fluxer_tauri build:renderer
  ```
- Запуск в режиме разработки: `fluxer_tauri\run-dev.bat` (или `pnpm --filter fluxer_tauri dev`).
- Релизная сборка установщиков + портативного `1-exe`: `fluxer_tauri\build-release.bat` (или `pnpm --filter fluxer_tauri build`).
  > На Windows перед запуском `cargo build` / `run-dev.bat` убедись, что предыдущий процесс `fluxer-tauri.exe` закрыт через системный трей (**Quit Fluxer**), иначе линковка вернёт `os error 5 (Access is denied)`.
