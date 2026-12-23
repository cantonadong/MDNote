param(
    [string]$LlvmBin = 'D:\Program\llvm-mingw\bin',
    [string]$Filter = ''
)
# Release profile: shares the dependencies already built by build.ps1.
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    $env:PATH = "$LlvmBin;$env:PATH"
    $env:RUSTFLAGS = '-C linker=ld.lld.exe -C linker-flavor=ld -C link-self-contained=yes'
    cargo +stable-x86_64-pc-windows-gnu test --release $Filter
    if ($LASTEXITCODE -ne 0) { throw 'Tests failed' }
} finally {
    Pop-Location
}
