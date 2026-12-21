$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$srcExe = Join-Path $repoRoot "target\release\imgview.exe"

if (-not (Test-Path $srcExe)) {
    Write-Host "Release binary not found at $srcExe. Run 'cargo build --release' first." -ForegroundColor Red
    exit 1
}

$installDir = Join-Path $env:LOCALAPPDATA "imgview"
$dstExe = Join-Path $installDir "imgview.exe"

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -Path $srcExe -Destination $dstExe -Force

Write-Host "Installed imgview to: $dstExe" -ForegroundColor Green
Write-Host "Registering file associations in Windows 11 (per-user, no admin required)..." -ForegroundColor Cyan

& $dstExe --register

Write-Host "Done! imgview is registered. You can assign your preferred image extensions in Windows 11 Settings -> Apps -> Default apps." -ForegroundColor Green
