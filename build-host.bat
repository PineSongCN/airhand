@echo off
title Build Airhand Windows installer
setlocal EnableExtensions DisableDelayedExpansion

rem One-click Windows installer build for the host/controller app.
rem Double-click this file. Building does NOT need administrator rights.
rem To use another relay, set AIRHAND_SERVER before running, or edit the default below.

cd /d "%~dp0"
set "ROOT=%CD%"
set "CLIENT=%ROOT%\client"

rem Toolchain: cargo first, then MinGW gcc/dlltool and cmake/ninja.
rem The portable .airhand-tools / pip paths are tried first. On machines where
rem they are absent (gcc.exe not found), fall back to the CLion-bundled toolchain.
rem Override any of them with AIRHAND_MINGW / AIRHAND_CMAKE / AIRHAND_NINJA.
set "TOOLCHAIN_EXTRA=%USERPROFILE%\.airhand-tools\mingw64\bin;%APPDATA%\Python\Python313\Scripts"
set "CLION=D:\software\CLion 2025.3.1\bin"
if exist "%CLION%\mingw\bin\gcc.exe" set "TOOLCHAIN_EXTRA=%TOOLCHAIN_EXTRA%;%CLION%\mingw\bin"
if exist "%CLION%\cmake\win\x64\bin\cmake.exe" set "TOOLCHAIN_EXTRA=%TOOLCHAIN_EXTRA%;%CLION%\cmake\win\x64\bin"
if exist "%CLION%\ninja\win\x64\ninja.exe" set "TOOLCHAIN_EXTRA=%TOOLCHAIN_EXTRA%;%CLION%\ninja\win\x64"
if defined AIRHAND_MINGW set "TOOLCHAIN_EXTRA=%AIRHAND_MINGW%;%TOOLCHAIN_EXTRA%"
if defined AIRHAND_CMAKE set "TOOLCHAIN_EXTRA=%AIRHAND_CMAKE%;%TOOLCHAIN_EXTRA%"
if defined AIRHAND_NINJA set "TOOLCHAIN_EXTRA=%AIRHAND_NINJA%;%TOOLCHAIN_EXTRA%"
set "PATH=%USERPROFILE%\.cargo\bin;%TOOLCHAIN_EXTRA%;%PATH%"

rem Use Ninja consistently (CMake remembers the generator in CMakeCache.txt;
rem a leftover cache from a different generator makes the build fail).
set "CMAKE_GENERATOR=Ninja"
for /d %%H in ("%CLIENT%\src-tauri\target\release\build\opusic-sys\*") do (
  if exist "%%H\out\build\CMakeCache.txt" del /F /Q "%%H\out\build\CMakeCache.txt" >nul 2>&1
  if exist "%%H\out\build\CMakeFiles" rmdir /S /Q "%%H\out\build\CMakeFiles" >nul 2>&1
)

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

rem Sync MinGW runtime DLLs from the active toolchain into windows/mingw/.
rem Import names differ between toolchains (plain vs _64-suffixed) and the
rem C++ runtime has transitive deps (libstdc++ -> libgcc_s -> libwinpthread),
rem so copy EVERY lib*.dll from the active toolchain rather than a fixed list.
rem tauri.windows.conf.json bundles windows/mingw/* as a whole.
set "GCC_BIN="
for /f "delims=" %%G in ('where gcc 2^>nul') do if not defined GCC_BIN set "GCC_BIN=%%~dpG"
if defined GCC_BIN (
  for %%F in ("%GCC_BIN%lib*.dll") do if exist "%%F" copy /Y "%%F" "%CLIENT%\src-tauri\windows\mingw\" >nul
)

if not defined AIRHAND_SERVER set "AIRHAND_SERVER=rd.aie.10000.wiki:4433"
echo [INFO] Relay: %AIRHAND_SERVER%

rem Update source: check for new versions in this repo's GitHub Releases (v2 branch
rem dev builds are published there by .github/workflows/dev-release.yml). Builds made
rem here can then auto-update from the fork's releases; set AIRHAND_UPDATE_REPO to
rem another owner/repo before running to use a different source.
if not defined AIRHAND_UPDATE_REPO set "AIRHAND_UPDATE_REPO=PineSongCN/airhand"
echo [INFO] Update repo: %AIRHAND_UPDATE_REPO%

rem 不能在括号块里用 %RC%：这里禁用了 delayed expansion，%RC% 会在解析时
rem 就展开成旧值（通常是空的），npm ci 成功后也会误判成失败。改用标号跳转，
rem 让 %ERRORLEVEL% 在执行时展开。
if not exist "%CLIENT%\node_modules\@tauri-apps\cli" goto install_deps
goto after_deps

:install_deps
echo [INFO] Installing npm dependencies with npm ci ...
pushd "%CLIENT%"
if errorlevel 1 goto :fail
call npm ci
set "RC=%ERRORLEVEL%"
popd
if not "%RC%"=="0" goto :fail

:after_deps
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
rem Newer Tauri builds put the bundle under the target-triple directory.
for %%F in ("%CLIENT%\src-tauri\target\x86_64-pc-windows-msvc\release\bundle\nsis\Airhand_*_x64-setup.exe") do if exist "%%F" set "SETUP=%%F"
if not defined SETUP (
  echo [ERROR] Build finished but no installer was found.
  goto :fail
)

if not exist "%ROOT%\release" mkdir "%ROOT%\release"
for %%F in ("%SETUP%") do set "SETUP_NAME=%%~nxF"
rem release/ holds the shippable installers, so it also keeps only the latest one.
rem Stale packages are confusing and could be installed by mistake. A package
rem still open in File Explorer cannot be deleted; warn about it rather than
rem failing the whole build. The current build is the only one exempt, since a
rem repeated build of one version reuses the same filename.
for %%F in ("%ROOT%\release\Airhand_*.exe") do (
  if /I not "%%~nxF"=="%SETUP_NAME%" del /F /Q "%%F" >nul 2>&1
  if exist "%%F" echo [WARN] Cannot remove locked stale package: %%~nxF
)
copy /Y "%SETUP%" "%ROOT%\release\" >nul
if errorlevel 1 goto :fail
if not defined AIRHAND_NO_OPEN start "" "%ROOT%\release"
echo.
echo [OK] Installer: %ROOT%\release\%SETUP_NAME%
echo      Copied to the folder opened in File Explorer.
echo      Copy this file to the remote computer and run it to update the host.
if not defined AIRHAND_NO_PAUSE pause
exit /b 0

:fail
echo.
echo [FAILED] The build did not complete.
if not defined AIRHAND_NO_PAUSE pause
exit /b 1
