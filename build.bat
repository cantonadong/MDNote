@echo off
setlocal

cd /d "%~dp0"
set "TARGET=%~dp0build\bin\MDNote.exe"
set "BUILT=%~dp0slint-demo\target\release\mdnote-slint-demo.exe"
if not defined LLVM_BIN set "LLVM_BIN=D:\Program\llvm-mingw\bin"
set "PATH=%LLVM_BIN%;%PATH%"
set "RUSTFLAGS=-C linker=ld.lld.exe -C linker-flavor=ld -C link-self-contained=yes"
set "CARGO_TARGET_DIR=%~dp0slint-demo\target"

where cargo.exe >nul 2>nul
if errorlevel 1 (
  echo [ERROR] cargo.exe was not found. Install Rust with the stable-x86_64-pc-windows-gnu toolchain.
  goto :failed
)
where x86_64-w64-mingw32-windres.exe >nul 2>nul
if errorlevel 1 (
  echo [ERROR] llvm-mingw was not found. Set LLVM_BIN to its bin directory.
  goto :failed
)

echo [1/2] Building...
rem Built before anything is closed: a failed build leaves the running program alone.
pushd slint-demo
cargo +stable-x86_64-pc-windows-gnu build --release
set "RESULT=%ERRORLEVEL%"
popd
if not "%RESULT%"=="0" (
  echo [ERROR] Build failed.
  goto :failed
)

echo [2/2] Replacing build\bin\MDNote.exe...
rem Only asks: a normal close saves what is open. It is never killed, a question that is
rem still open could be about unsaved text.
if not exist "%~dp0build\bin" mkdir "%~dp0build\bin"
taskkill /IM MDNote.exe >nul 2>nul
powershell.exe -NoProfile -Command "$p=Get-Process MDNote -ErrorAction SilentlyContinue; if($p){ $p | Wait-Process -Timeout 30 -ErrorAction SilentlyContinue }"
copy /Y "%BUILT%" "%TARGET%" >nul
if errorlevel 1 (
  echo [ERROR] MDNote.exe could not be replaced. Close MDNote and run this again.
  goto :failed
)

echo.
echo Build complete: %TARGET%
powershell.exe -NoProfile -Command "$f=Get-Item -LiteralPath $env:TARGET; Write-Host ('Size:   ' + $f.Length + ' bytes'); Write-Host ('SHA256: ' + (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash)"
exit /b 0

:failed
echo.
echo Build did not update: %TARGET%
echo Press any key to close this window...
pause >nul
exit /b 1
