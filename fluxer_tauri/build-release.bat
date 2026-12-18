@echo off
setlocal
cd /d "%~dp0\.."

echo [1/3] Building Tauri window.electron bridge...
call pnpm --filter fluxer_tauri build:bridge
if errorlevel 1 (
    echo Failed to build bridge.
    pause
    exit /b 1
)

echo [2/3] Building Fluxer Tauri release bundle and portable binary...
call pnpm --filter fluxer_tauri build
if errorlevel 1 (
    echo Failed to build release bundle.
    pause
    exit /b 1
)

echo [3/3] Copying single-file portable executable...
if exist "target\release\fluxer-tauri.exe" (
    if not exist "target\release\bundle\portable" mkdir "target\release\bundle\portable"
    copy /Y "target\release\fluxer-tauri.exe" "target\release\bundle\portable\Fluxer_windows_x64_portable.exe" >nul
)

echo.
echo Build complete!
echo   - Portable (1 exe): target\release\bundle\portable\Fluxer_windows_x64_portable.exe
echo   - Installers      : target\release\bundle\nsis\ and target\release\bundle\msi\
pause
endlocal
