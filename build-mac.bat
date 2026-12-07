@echo off
title Build Airhand macOS installers
setlocal EnableExtensions DisableDelayedExpansion

rem Windows cannot cross-compile Tauri macOS bundles. This script pushes a mac-* tag
rem so GitHub Actions builds the DMGs on a macOS runner and uploads them as artifacts.
rem It builds the COMMITTED code: commit and push your changes first.

cd /d "%~dp0"
set "ROOT=%CD%"

where git >nul 2>&1
if errorlevel 1 (
  echo [ERROR] git not found. Install Git for Windows first.
  goto :fail
)

git rev-parse --is-inside-work-tree >nul 2>&1
if errorlevel 1 (
  echo [ERROR] %ROOT% is not a git repository.
  goto :fail
)

git diff --quiet
if errorlevel 1 goto :dirty
git diff --cached --quiet
if errorlevel 1 goto :dirty
goto :clean

:dirty
echo [ERROR] You have uncommitted changes. Commit them first: CI builds the committed revision, not the working tree.
goto :fail

:clean

set "STAMP="
for /f "usebackq delims=" %%I in (`powershell -NoProfile -Command "Get-Date -Format yyyyMMdd-HHmmss"`) do set "STAMP=%%I"
if not defined STAMP set "STAMP=%RANDOM%"
set "TAG=mac-%STAMP%"

echo [INFO] This will push tag %TAG% to origin and trigger the macOS build on GitHub Actions.
echo [INFO] Only committed code is built.

git tag -d "%TAG%" >nul 2>&1
git tag "%TAG%"
if errorlevel 1 (
  echo [ERROR] Failed to create tag %TAG%.
  goto :fail
)
git push origin "%TAG%"
if errorlevel 1 (
  echo [ERROR] Failed to push tag. Check your Git remote/credentials.
  git tag -d "%TAG%" >nul 2>&1
  goto :fail
)

set "URL=https://github.com/PineSongCN/airhand/actions"
if not defined AIRHAND_NO_OPEN start "" "%URL%"

echo.
echo [OK] Tag %TAG% pushed. GitHub Actions is building arm64 and x64 DMGs.
echo      Actions - All workflows: %URL%
echo      Click "Build macOS installers" in the left sidebar to see this run.
echo      GitHub Actions search does not support tag filtering yet, so don't use a ?query=tag: link.
echo      When it finishes, download artifacts macos-arm64 / macos-x64 and unzip them to get the .dmg files.
if not defined AIRHAND_NO_PAUSE pause
exit /b 0

:fail
echo.
echo [FAILED] Could not start the macOS build.
if not defined AIRHAND_NO_PAUSE pause
exit /b 1
