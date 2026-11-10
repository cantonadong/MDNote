param(
    [string]$LlvmBin = 'C:\Users\Me\AppData\Local\HookshotBuilder\versions\v2.0.7\HookshotBuilder\tools\llvm-mingw\bin'
)
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    $env:PATH = "$LlvmBin;$env:PATH"
    $env:RUSTFLAGS = '-C linker=ld.lld.exe -C linker-flavor=ld -C link-self-contained=yes'
    Get-Process -Name mdnote-slint-demo -ErrorAction SilentlyContinue | Stop-Process -Force
    cargo +stable-x86_64-pc-windows-gnu build --release
    if ($LASTEXITCODE -ne 0) { throw 'Slint demo build failed' }
    Get-Item target/release/mdnote-slint-demo.exe | Select-Object FullName, Length, LastWriteTime
} finally {
    Pop-Location
}
