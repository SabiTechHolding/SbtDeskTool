@echo off
setlocal
cd /d "%~dp0"

where npm >nul 2>&1
if errorlevel 1 (
  echo ERROR: Node.js/npm was not found in PATH.
  exit /b 1
)

where cargo >nul 2>&1
if errorlevel 1 (
  if not exist "%USERPROFILE%\.cargo\bin\cargo.exe" (
    echo ERROR: Rust/cargo was not found in PATH or %%USERPROFILE%%\.cargo\bin.
    exit /b 1
  )
  set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
)

if not exist node_modules\ (
  call npm ci
  if errorlevel 1 exit /b 1
)

set "CARGO_TARGET_DIR=%CD%\target"
if /i "%~1"=="--debug" (
  shift
  echo Starting SbtDeskTool locally in debug mode...
  call npm run tauri dev -- %1 %2 %3 %4 %5 %6 %7 %8 %9
  exit /b %errorlevel%
)

echo Starting SbtDeskTool locally...
call npm run tauri -- dev --release %*
exit /b %errorlevel%
