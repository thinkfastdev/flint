# FLINT Windows Installer (Zero external installer frameworks)
# Installs fl.exe, flint.exe, flint-svc.exe, adds to PATH, creates Start Menu shortcut,
# and optionally installs the read-only NTFS Windows Service (when run as Administrator).
param(
    [string]$InstallDir = "",
    [switch]$WithService,
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if (-not $InstallDir) {
    $InstallDir = if ($isAdmin) { "$env:ProgramFiles\FLINT" } else { "$env:LOCALAPPDATA\FLINT" }
}

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$candidates = @($scriptDir, (Join-Path $scriptDir "..\target\release"))
$srcDir = $candidates | Where-Object { Test-Path (Join-Path $_ "flint.exe") } | Select-Object -First 1
if (-not $srcDir) {
    throw "Could not find flint.exe next to install.ps1 or in target\release."
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
foreach ($bin in @("fl.exe", "flint.exe", "flint-svc.exe")) {
    $src = Join-Path $srcDir $bin
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $InstallDir $bin) -Force
    }
}

# Add InstallDir to User PATH if not already present
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($userPath -notlike "*$InstallDir*") {
    $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
}

# Create Start Menu shortcut
$startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$shell = New-Object -ComObject WScript.Shell
$lnk = $shell.CreateShortcut((Join-Path $startMenu "FLINT.lnk"))
$lnk.TargetPath = Join-Path $InstallDir "flint.exe"
$lnk.WorkingDirectory = $InstallDir
$lnk.Description = "FLINT — Strike once. Find anything."
$lnk.Save()

if ($AutoStart) {
    $startupDir = [Environment]::GetFolderPath("Startup")
    $slnk = $shell.CreateShortcut((Join-Path $startupDir "FLINT.lnk"))
    $slnk.TargetPath = Join-Path $InstallDir "flint.exe"
    $slnk.WorkingDirectory = $InstallDir
    $slnk.Save()
}

if ($WithService) {
    if (-not $isAdmin) {
        Write-Warning "Skipping FlintIndexService install (requires Administrator)."
    } else {
        & (Join-Path $InstallDir "fl.exe") service install
    }
}

Write-Host "Installed FLINT to $InstallDir" -ForegroundColor Green
Write-Host "Run 'fl index' (or launch FLINT from Start Menu) to get started."
