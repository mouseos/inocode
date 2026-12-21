# Builds the GUI and the server of this repository with the `gui` profile, then starts the GUI.
# The GUI starts the server beside it when none answers.
#
#   launch.ps1            build, then start the GUI
#   launch.ps1 -NoStart   build only
param([switch]$NoStart)

$ErrorActionPreference = 'Stop'
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
Push-Location $root
try {
    cargo build -p inocode-desktop -p inocode-server --profile gui
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    Pop-Location
}
if (-not $NoStart) {
    Start-Process (Join-Path $root 'target\gui\inocode-desktop.exe') -WorkingDirectory $root
}
