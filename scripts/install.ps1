$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$srcExe = Join-Path $repoRoot "target\release\imgview.exe"

if (-not (Test-Path $srcExe)) {
    Write-Host "Release binary not found at $srcExe. Run 'cargo build --release' first." -ForegroundColor Red
    exit 1
}

$installDir = Join-Path $env:LOCALAPPDATA "imgview"
$dstExe = Join-Path $installDir "imgview.exe"
$configDir = Join-Path $env:APPDATA "imgview"
$configPath = Join-Path $configDir "config.json"
$backupPath = Join-Path $configDir "config.json.bak"
$legacyConfigPath = Join-Path $installDir "config.json"

# Gracefully close any running installed imgview instances so they flush their settings
# and release the file lock on the installed binary (leave dev/other binaries untouched).
$running = @(Get-Process -Name "imgview" -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -eq $dstExe } catch { $false }
})
if ($running.Count -gt 0) {
    Write-Host "Closing running imgview instance(s) to preserve settings before updating..." -ForegroundColor Cyan
    foreach ($proc in $running) {
        try {
            $null = $proc.CloseMainWindow()
        } catch {}
    }
    foreach ($proc in $running) {
        try {
            if (-not $proc.WaitForExit(3000)) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                $null = $proc.WaitForExit(2000)
            }
        } catch {}
    }
}

# Carry over a legacy local config if no roaming config exists yet.
if (-not (Test-Path $configPath) -and (Test-Path $legacyConfigPath)) {
    New-Item -ItemType Directory -Force -Path $configDir | Out-Null
    Copy-Item -Path $legacyConfigPath -Destination $configPath -Force
    Write-Host "Carried over settings from $legacyConfigPath to $configPath" -ForegroundColor Cyan
}

# Back up existing settings before replacing the binary or migrating schema.
$hadConfig = Test-Path $configPath
if ($hadConfig) {
    New-Item -ItemType Directory -Force -Path $configDir | Out-Null
    Copy-Item -Path $configPath -Destination $backupPath -Force
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
$copied = $false
for ($attempt = 1; $attempt -le 5; $attempt++) {
    try {
        Copy-Item -Path $srcExe -Destination $dstExe -Force
        $copied = $true
        break
    } catch {
        if ($attempt -eq 5) { throw }
        Start-Sleep -Milliseconds (200 * $attempt)
    }
}

Write-Host "Installed imgview to: $dstExe" -ForegroundColor Green
Write-Host "Registering file associations in Windows 11 (per-user, no admin required)..." -ForegroundColor Cyan

$regProc = Start-Process -FilePath $dstExe -ArgumentList "--register" -Wait -PassThru -NoNewWindow
if ($regProc.ExitCode -ne 0) {
    Write-Host "Warning: imgview --register exited with code $($regProc.ExitCode)." -ForegroundColor Yellow
}

if ($hadConfig) {
    $migProc = Start-Process -FilePath $dstExe -ArgumentList "--migrate-config" -Wait -PassThru -NoNewWindow
    if ($migProc.ExitCode -ne 0 -or -not (Test-Path $configPath) -or (Get-Item $configPath).Length -eq 0) {
        Copy-Item -Path $backupPath -Destination $configPath -Force
        Write-Host "Config migration failed; restored original settings from $backupPath" -ForegroundColor Yellow
        exit 1
    }
    Write-Host "Preserved and migrated settings at: $configPath (backup: $backupPath)" -ForegroundColor Green
} else {
    Write-Host "No existing settings found at $configPath (defaults will be created on first launch)." -ForegroundColor Cyan
}

if ($regProc.ExitCode -eq 0) {
    Write-Host "Done! imgview is registered. You can assign your preferred image extensions in Windows 11 Settings -> Apps -> Default apps." -ForegroundColor Green
} else {
    Write-Host "Installed imgview to $dstExe, but file association registration returned exit code $($regProc.ExitCode)." -ForegroundColor Yellow
}
