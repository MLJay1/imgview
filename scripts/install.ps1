# -Release: as fast as the published version, but every build takes minutes.
param(
    [switch]$NoBuild,
    [switch]$ForceBuild,
    [switch]$Release
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$buildProfile = if ($Release) { "release" } else { "local" }
$srcExe = Join-Path $repoRoot "target\$buildProfile\imgview.exe"

# Automatically build the latest binary if missing, forced, or older than source files.
$needsBuild = $ForceBuild -or (-not (Test-Path $srcExe))
if (-not $needsBuild -and -not $NoBuild) {
    $exeTime = (Get-Item $srcExe).LastWriteTimeUtc
    $watchFiles = @()
    foreach ($f in @("Cargo.toml", "Cargo.lock", "build.rs")) {
        $p = Join-Path $repoRoot $f
        if (Test-Path $p) { $watchFiles += Get-Item $p }
    }
    $srcDir = Join-Path $repoRoot "src"
    if (Test-Path $srcDir) {
        $watchFiles += Get-ChildItem -Path $srcDir -Recurse -File -Filter "*.rs"
    }
    $newer = $watchFiles | Where-Object { $_.LastWriteTimeUtc -gt $exeTime } | Select-Object -First 1
    if ($newer) {
        $needsBuild = $true
    }
}

if ($needsBuild) {
    if ($NoBuild) {
        Write-Host "Binary not found at $srcExe. Run 'cargo build --profile $buildProfile' first (or omit -NoBuild)." -ForegroundColor Red
        exit 1
    }
    Write-Host "Building the latest version (cargo build --profile $buildProfile)..." -ForegroundColor Cyan
    Push-Location $repoRoot
    try {
        & cargo build --profile $buildProfile
        if ($LASTEXITCODE -ne 0) {
            Write-Host "cargo build failed with exit code $LASTEXITCODE." -ForegroundColor Red
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path $srcExe)) {
    Write-Host "Binary not found at $srcExe." -ForegroundColor Red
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
for ($attempt = 1; $attempt -le 5; $attempt++) {
    try {
        Copy-Item -Path $srcExe -Destination $dstExe -Force
        break
    } catch {
        if ($attempt -eq 5) { throw }
        Start-Sleep -Milliseconds (200 * $attempt)
    }
}

Write-Host "Installed imgview to: $dstExe" -ForegroundColor Green

# Create/refresh Start Menu shortcut so searching "imgview" in Windows Search opens the latest installed app.
$programsDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$shortcutPath = Join-Path $programsDir "imgview.lnk"
New-Item -ItemType Directory -Force -Path $programsDir | Out-Null

# Clean up any stale duplicate shortcuts in Start Menu so Windows Search only indexes the latest app.
$staleSubdir = Join-Path $programsDir "imgview"
if (Test-Path $staleSubdir) {
    Remove-Item -Path $staleSubdir -Recurse -Force -ErrorAction SilentlyContinue
}

$wsh = New-Object -ComObject WScript.Shell
$shortcut = $wsh.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $dstExe
$shortcut.WorkingDirectory = $installDir
$shortcut.IconLocation = "$dstExe,0"
$shortcut.Description = "imgview - Ultra-fast, lightweight image viewer"
$shortcut.Save()
# Touch timestamp to nudge Windows Search indexer to refresh immediately.
(Get-Item $shortcutPath).LastWriteTime = Get-Date
Write-Host "Updated Start Menu shortcut for Windows Search: $shortcutPath" -ForegroundColor Green

# Register HKCU App Paths so Win+R ("imgview") and Windows Search resolve directly to the installed exe.
$appPathsKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\imgview.exe"
New-Item -Path $appPathsKey -Force | Out-Null
Set-ItemProperty -Path $appPathsKey -Name "(Default)" -Value $dstExe
Set-ItemProperty -Path $appPathsKey -Name "Path" -Value $installDir

# Ensure %LOCALAPPDATA%\imgview is on the user's PATH for CLI/Search launch parity.
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$normInstall = $installDir.TrimEnd('\').ToLowerInvariant()
$pathEntries = @()
if (-not [string]::IsNullOrWhiteSpace($userPath)) {
    $pathEntries = @($userPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
}
$hasInstallDir = $false
foreach ($entry in $pathEntries) {
    if ($entry.Trim().TrimEnd('\').ToLowerInvariant() -eq $normInstall) {
        $hasInstallDir = $true
        break
    }
}
if (-not $hasInstallDir) {
    $newUserPath = if ($pathEntries.Count -gt 0) {
        ($pathEntries + $installDir) -join ';'
    } else {
        $installDir
    }
    [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")
    Write-Host "Added $installDir to your user PATH." -ForegroundColor Cyan
}

Write-Host "Registering file associations in Windows 11 (per-user, no admin required)..." -ForegroundColor Cyan
$regProc = Start-Process -FilePath $dstExe -ArgumentList "--register" -Wait -PassThru -NoNewWindow
if ($regProc.ExitCode -ne 0) {
    Write-Host "Warning: imgview --register exited with code $($regProc.ExitCode)." -ForegroundColor Yellow
}

# Notify Windows Shell & Start Menu indexer that shortcuts and environment changed.
try {
    Add-Type -Namespace ImgViewShell -Name Notify -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("shell32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern void SHChangeNotify(uint wEventId, uint uFlags, string dwItem1, string dwItem2);
'@ -ErrorAction SilentlyContinue
    # SHCNE_UPDATEDIR (0x1000) | SHCNF_PATHW (0x0005)
    [ImgViewShell.Notify]::SHChangeNotify(0x1000, 0x0005, $programsDir, $null)
} catch {}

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
    Write-Host "Done! You can now search 'imgview' in Windows Search (or Win+R) to launch the latest version, and assign default file types in Windows Settings -> Apps -> Default apps." -ForegroundColor Green
} else {
    Write-Host "Installed imgview to $dstExe, but file association registration returned exit code $($regProc.ExitCode)." -ForegroundColor Yellow
}
