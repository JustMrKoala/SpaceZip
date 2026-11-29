# Bouwt target\release\Setup.exe.
#
# Setup.exe is gewoon een kopie van spacezip.exe. Het programma ziet aan zijn eigen
# naam (met "setup" erin) dat het bij een dubbelklik zonder argumenten de installatie
# moet starten. Er is dus geen script, geen PowerShell en geen IExpress nodig.
#
# Eerst wordt de shell-DLL voor het Windows 11-menu gebouwd. spacezip.exe neemt die
# daarna in zich op (zie build.rs), samen met het sparse pakket uit installer\sparse.
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent

function Invoke-Cargo([string[]]$cargoArgs) {
    # cargo schrijft voortgang naar stderr; met "Stop" zou PowerShell 5.1 dat als fout zien.
    $ErrorActionPreference = "Continue"
    & cargo @cargoArgs
    $code = $LASTEXITCODE
    $ErrorActionPreference = "Stop"
    if ($code -ne 0) { throw "cargo $($cargoArgs -join ' ') mislukte (exitcode $code)" }
}

Push-Location $root
try {
    Invoke-Cargo @("build", "--release", "-p", "spacezip-shell")
    $env:SPACEZIP_SHELL_DLL = Join-Path $root "target\release\spacezip_shell.dll"
    try {
        Invoke-Cargo @("build", "--release", "-p", "spacezip")
    } finally {
        Remove-Item Env:SPACEZIP_SHELL_DLL
    }
} finally {
    Pop-Location
}
$exe = Join-Path $root "target\release\spacezip.exe"
$target = Join-Path $root "target\release\Setup.exe"
Copy-Item -Force $exe $target

# Markeer Setup.exe als vensterprogramma (subsystem 2), zodat een dubbelklik geen
# opdrachtvenster opent. De installatie zet de kopie in de installatiemap weer op
# console (3), zodat spacezip in een terminal blijft werken.
$bytes = [System.IO.File]::ReadAllBytes($target)
$pe = [BitConverter]::ToInt32($bytes, 0x3C)
$offset = $pe + 4 + 20 + 68
if ([BitConverter]::ToUInt16($bytes, $offset) -ne 3) { throw "onverwacht subsystem in $target" }
$bytes[$offset] = 2
$bytes[$offset + 1] = 0
[System.IO.File]::WriteAllBytes($target, $bytes)
Write-Output "Gemaakt: $target ($((Get-Item $target).Length) bytes)"
