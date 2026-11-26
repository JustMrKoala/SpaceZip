# SpaceZip installer voor de huidige gebruiker (geen beheerdersrechten nodig).
# Gebruik: zet install.ps1 naast spacezip.exe en voer uit in PowerShell:
#   .\install.ps1                 (vraagt per stap om bevestiging)
#   .\install.ps1 -Yes            (doet alles zonder vragen)
#   .\install.ps1 -Uninstall      (verwijdert programma, PATH-regel en contextmenu)
param(
    [switch]$Yes,
    [switch]$Uninstall
)
$ErrorActionPreference = "Stop"

$installDir = Join-Path $env:LOCALAPPDATA "Programs\SpaceZip"
$exeTarget = Join-Path $installDir "spacezip.exe"
$source = Join-Path $PSScriptRoot "spacezip.exe"

function Confirm-Step([string]$question) {
    if ($Yes) { return $true }
    $answer = Read-Host "$question [j/N]"
    return $answer -match '^(j|ja|y|yes)$'
}

function Remove-UserPathEntry([string]$dir) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not $current) { return }
    $parts = $current -split ";" | Where-Object { $_ -and ($_ -ne $dir) }
    [Environment]::SetEnvironmentVariable("Path", ($parts -join ";"), "User")
}

function Add-UserPathEntry([string]$dir) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = @()
    if ($current) { $parts = $current -split ";" | Where-Object { $_ } }
    if ($parts -notcontains $dir) {
        $parts += $dir
        [Environment]::SetEnvironmentVariable("Path", ($parts -join ";"), "User")
    }
}

if ($Uninstall) {
    if (Test-Path $exeTarget) {
        & $exeTarget uninstall-context-menu 2>$null
    }
    Remove-UserPathEntry $installDir
    if (Test-Path $installDir) { Remove-Item -Recurse -Force $installDir }
    Write-Output "SpaceZip is verwijderd."
    exit 0
}

if (-not (Test-Path $source)) {
    throw "spacezip.exe niet gevonden naast install.ps1 ($PSScriptRoot)."
}

if (-not (Confirm-Step "SpaceZip installeren in $installDir ?")) {
    Write-Output "Afgebroken."
    exit 0
}
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -Force $source $exeTarget
Write-Output "Gekopieerd naar $exeTarget"

if (Confirm-Step "Map $installDir toevoegen aan je PATH (alleen voor jouw account)?") {
    Add-UserPathEntry $installDir
    Write-Output "PATH bijgewerkt. Open een nieuw terminalvenster om het te gebruiken."
}

if (Confirm-Step "Rechtermuisklikmenu voor .zip-bestanden toevoegen (alleen voor jouw account)?") {
    & $exeTarget install-context-menu
}

Write-Output "Klaar. Test met: spacezip --version"
