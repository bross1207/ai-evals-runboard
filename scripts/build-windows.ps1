# Builds Runboard for Windows.
#
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
#       builds target\release\bundle\Runboard\Runboard.exe
#
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Install
#       also copies it to %LOCALAPPDATA%\Programs\Runboard and adds a
#       Start Menu shortcut, for this user only (no administrator rights)
#
# Needs the Rust toolchain (https://rustup.rs), which on Windows also needs
# Microsoft's C++ Build Tools; the Rust installer offers to set those up.
param(
    [switch]$Install
)

$ErrorActionPreference = "Stop"
$AppName = "Runboard"
$BinName = "runboard"

if ($env:OS -ne "Windows_NT") {
    Write-Host "This script builds the Windows app and must be run on Windows."
    Write-Host "On a Mac, use: bash scripts/bundle-macos.sh"
    exit 1
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host "Rust is not installed (the 'cargo' command was not found)."
    Write-Host "Install it from https://rustup.rs, open a new terminal, and run this again."
    exit 1
}

# The script lives in scripts\, one level below the project.
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$VersionLine = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1
$Version = $VersionLine.Matches[0].Groups[1].Value

Write-Host "Building $BinName $Version (release). The first build takes a few minutes."
cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Host "The build failed. See the messages above."
    exit $LASTEXITCODE
}

$Out = Join-Path $Root "target\release\bundle\$AppName"
if (Test-Path $Out) {
    Remove-Item -Recurse -Force $Out
}
New-Item -ItemType Directory -Force -Path $Out | Out-Null
Copy-Item (Join-Path $Root "target\release\$BinName.exe") (Join-Path $Out "$AppName.exe")
Copy-Item (Join-Path $Root "assets\icon.ico") (Join-Path $Out "$AppName.ico")
Write-Host "Built $Out\$AppName.exe"

if (-not $Install) {
    Write-Host "Run it from there, or run this script again with -Install to add it to the Start Menu."
    exit 0
}

$Dest = Join-Path $env:LOCALAPPDATA "Programs\$AppName"
New-Item -ItemType Directory -Force -Path $Dest | Out-Null
try {
    Copy-Item -Force (Join-Path $Out "*") $Dest
}
catch {
    Write-Host "Could not replace the installed copy in $Dest."
    Write-Host "If $AppName is running, close it and run this again."
    exit 1
}

# A Start Menu shortcut for this user, with the app's icon.
$Programs = [Environment]::GetFolderPath("Programs")
$Shell = New-Object -ComObject WScript.Shell
$Shortcut = $Shell.CreateShortcut((Join-Path $Programs "$AppName.lnk"))
$Shortcut.TargetPath = Join-Path $Dest "$AppName.exe"
$Shortcut.WorkingDirectory = $Dest
$Shortcut.IconLocation = Join-Path $Dest "$AppName.ico"
$Shortcut.Description = "Dashboard for AI agent runs and evals"
$Shortcut.Save()

Write-Host "Installed to $Dest"
Write-Host "$AppName is now in the Start Menu. To remove it, delete that folder and the shortcut."
