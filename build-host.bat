@echo off
title Build Airhand Windows installer
setlocal EnableExtensions DisableDelayedExpansion

rem One-click Windows installer build for the host/controller app.
rem Double-click this file. Building does NOT need administrator rights.
rem To use another relay, set AIRHAND_SERVER before running, or edit the default below.

cd /d "%~dp0"
set "ROOT=%CD%"
set "CLIENT=%ROOT%\client"

rem Portable toolchain used on this machine: MinGW gcc/dlltool, pip cmake/ninja, cargo.
set "PATH=%USERPROFILE%\.cargo\bin;%USERPROFILE%\.airhand-tools\mingw64\bin;%APPDATA%\Python\Python313\Scripts;%PATH%"

rem Node.js: WorkBuddy-managed portable Node, then common system installs.
set "NODE_DIR="
for /d %%D in ("%USERPROFILE%\.workbuddy\binaries\node\versions\*") do if exist "%%D\npm.cmd" set "NODE_DIR=%%D"
if defined NODE_DIR set "PATH=%NODE_DIR%;%PATH%"
if exist "%ProgramFiles%\nodejs\npm.cmd" set "PATH=%ProgramFiles%\nodejs;%PATH%"
if exist "%ProgramFiles(x86)%\nodejs\npm.cmd" set "PATH=%ProgramFiles(x86)%\nodejs;%PATH%"
if exist "%LOCALAPPDATA%\Programs\nodejs\npm.cmd" set "PATH=%LOCALAPPDATA%\Programs\nodejs;%PATH%"

if not exist "%CLIENT%\package.json" (
  echo [ERROR] Cannot find %CLIENT%\package.json
  goto :fail
)

where npm >nul 2>&1
if errorlevel 1 (
  echo [ERROR] npm not found. Install Node.js 20+ or check the Node.js PATH lines in build-host.bat.
  goto :fail
)
where cargo >nul 2>&1
if errorlevel 1 (
  echo [ERROR] cargo not found. Install Rust first.
  goto :fail
)

if not defined AIRHAND_SERVER set "AIRHAND_SERVER=111.229.181.38:4433"
echo [INFO] Relay: %AIRHAND_SERVER%

if not exist "%CLIENT%\node_modules\@tauri-apps\cli" (
  echo [INFO] Installing npm dependencies with npm ci ...
  pushd "%CLIENT%"
  if errorlevel 1 goto :fail
  call npm ci
  set "RC=%ERRORLEVEL%"
  popd
  if not "%RC%"=="0" goto :fail
)

echo [INFO] Building Windows NSIS installer ...
pushd "%CLIENT%"
if errorlevel 1 goto :fail
call npm run tauri build -- --bundles nsis
set "RC=%ERRORLEVEL%"
popd
if not "%RC%"=="0" (
  echo [ERROR] Build failed. See the messages above.
  goto :fail
)

set "SETUP="
for %%F in ("%CLIENT%\src-tauri\target\release\bundle\nsis\Airhand_*_x64-setup.exe") do if exist "%%F" set "SETUP=%%F"
if not defined SETUP (
  echo [ERROR] Build finished but no installer was found.
  goto :fail
)

if not exist "%ROOT%\dist" mkdir "%ROOT%\dist"
copy /Y "%SETUP%" "%ROOT%\dist\" >nul
if errorlevel 1 goto :fail

for %%F in ("%SETUP%") do set "SETUP_NAME=%%~nxF"
if not defined AIRHAND_NO_OPEN start "" "%ROOT%\dist"
echo.
echo [OK] Installer: %ROOT%\dist\%SETUP_NAME%
echo      Copied to the folder opened in File Explorer.
echo      Copy this file to the remote computer and run it to update the host.
if not defined AIRHAND_NO_PAUSE pause
exit /b 0

:fail
echo.
echo [FAILED] The build did not complete.
if not defined AIRHAND_NO_PAUSE pause
exit /b 1
