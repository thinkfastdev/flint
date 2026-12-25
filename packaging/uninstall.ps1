# FLINT Windows Uninstaller
param(
    [string]$InstallDir = ""
)

$ErrorActionPreference = "SilentlyContinue"
Stop-Process -Name "flint" -Force

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($isAdmin) {
    sc.exe stop FlintIndexService | Out-Null
    sc.exe delete FlintIndexService | Out-Null
}

$dirs = if ($InstallDir) { @($InstallDir) } else { @("$env:ProgramFiles\FLINT", "$env:LOCALAPPDATA\FLINT") }
foreach ($d in $dirs) {
    if (Test-Path $d) {
        Remove-Item $d -Recurse -Force
        Write-Host "Removed $d"
    }
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath -and $userPath -like "*$d*") {
        $cleaned = ($userPath -split ';' | Where-Object { $_ -and $_ -ne $d }) -join ';'
        [Environment]::SetEnvironmentVariable("Path", $cleaned, "User")
    }
}

Remove-Item (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\FLINT.lnk") -Force
Remove-Item (Join-Path ([Environment]::GetFolderPath("Startup")) "FLINT.lnk") -Force
Write-Host "FLINT uninstalled." -ForegroundColor Green
