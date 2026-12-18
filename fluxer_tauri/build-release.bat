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

echo [2/2] Building Fluxer Tauri release bundle...
call pnpm --filter fluxer_tauri build
if errorlevel 1 (
    echo Failed to build release bundle.
    pause
    exit /b 1
)

echo.
echo Build complete! Output is in target\release\ (binary) and target\release\bundle\ (installer).
pause
endlocal
