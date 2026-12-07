# Hustle Tracker — Windows Installer & Sync Setup
# Run in PowerShell from the extracted bundle folder:
#   powershell -ExecutionPolicy Bypass -File .\install-windows.ps1

$ErrorActionPreference = "Stop"

$InstallDir = Join-Path $env:LOCALAPPDATA "hustle-tracker"
$DataDir    = Join-Path $env:APPDATA "hustle-tracker"
$StartupDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Startup"

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

# Stop any existing daemon before replacing binaries
Get-Process -Name "hustle_daemon" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

Copy-Item -Force ".\hustle_daemon.exe" (Join-Path $InstallDir "hustle_daemon.exe")
if (Test-Path ".\hustle_tracker.exe") {
    Copy-Item -Force ".\hustle_tracker.exe" (Join-Path $InstallDir "hustle_tracker.exe")
}

Write-Host ""
Write-Host "=== Hustle Tracker Multi-Device Sync Setup ===" -ForegroundColor Cyan
$SyncUrl    = Read-Host "Enter your Linux hub URL (e.g. http://192.168.1.50:4242 or Tailscale IP)"
$SyncToken  = Read-Host "Enter your shared HUSTLE_SYNC_TOKEN"
$DeviceName = Read-Host "Device name for this PC (leave blank for $env:COMPUTERNAME)"
if ([string]::IsNullOrWhiteSpace($DeviceName)) { $DeviceName = $env:COMPUTERNAME }

$EnvContent = @"
HUSTLE_DEVICE_NAME=$DeviceName
HUSTLE_SYNC_URL=$SyncUrl
HUSTLE_SYNC_TOKEN=$SyncToken
HUSTLE_WEB_PORT=4242
"@

$EnvPath = Join-Path $DataDir ".env"
Set-Content -Path $EnvPath -Value $EnvContent -Encoding UTF8

# Create silent startup shortcut
$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut((Join-Path $StartupDir "HustleDaemon.lnk"))
$Shortcut.TargetPath = Join-Path $InstallDir "hustle_daemon.exe"
$Shortcut.WorkingDirectory = $InstallDir
$Shortcut.Description = "Hustle Tracker Background Activity Daemon"
$Shortcut.Save()

# Start daemon immediately
Start-Process -FilePath (Join-Path $InstallDir "hustle_daemon.exe") -WorkingDirectory $InstallDir

Write-Host ""
Write-Host "Installed and started hustle_daemon.exe!" -ForegroundColor Green
Write-Host "  Binaries:   $InstallDir"
Write-Host "  Config:     $EnvPath"
Write-Host "  Local UI:   http://127.0.0.1:4242"
Write-Host "  Syncing to: $SyncUrl (every 60s)"
