@echo off
setlocal
cd /d "%~dp0\.."

echo [1/2] Building Tauri window.electron bridge...
call pnpm --filter fluxer_tauri build:bridge
if errorlevel 1 (
    echo Failed to build bridge.
    pause
    exit /b 1
)

echo [2/2] Starting Fluxer Tauri...
cargo run -p fluxer-tauri
if errorlevel 1 (
    echo Failed to run Fluxer Tauri.
    pause
    exit /b 1
)

endlocal
