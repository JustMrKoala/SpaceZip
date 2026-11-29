# Maakt de RAR-fixtures opnieuw met WinRAR (Rar.exe). De bronbestanden in src\ zijn de
# verwachte uitvoer; de tests vergelijken byte voor byte. Alleen nodig als je de
# fixtures wilt vervangen; de tests zelf hebben WinRAR niet nodig.
param([string]$Rar = "$env:ProgramFiles\WinRAR\Rar.exe")
$ErrorActionPreference = "Stop"
$here = $PSScriptRoot
$src = Join-Path $here "src"

if (-not (Test-Path $src)) {
    New-Item -ItemType Directory -Force (Join-Path $src "map\sub") | Out-Null
    $rng = [System.Random]::new(7)
    $b = New-Object byte[] 65536; $rng.NextBytes($b); [IO.File]::WriteAllBytes((Join-Path $src "map\ruis.bin"), $b)
    $b = New-Object byte[] 40000; $rng.NextBytes($b); [IO.File]::WriteAllBytes((Join-Path $src "ruis2.bin"), $b)
    [IO.File]::WriteAllText((Join-Path $src "map\sub\tekst.txt"), ("de kat zat op de mat`n" * 3000))
    [IO.File]::WriteAllText((Join-Path $src "leeg.txt"), "")
    [IO.File]::WriteAllText((Join-Path $src "geheim.txt"), "dit bestand wordt met een wachtwoord ingepakt`n")
}

Get-ChildItem $here -Filter *.rar | Remove-Item
Push-Location $src
try {
    $plain = @("map", "ruis2.bin", "leeg.txt")
    & $Rar a -r -idq -ma5 (Join-Path $here "winrar5.rar") @plain
    & $Rar a -r -idq -ma5 -s (Join-Path $here "winrar5_solid.rar") @plain
    & $Rar a -r -idq -ma5 (Join-Path $here "winrar5_enc.rar") @plain
    & $Rar a -idq -ma5 -pgeheim (Join-Path $here "winrar5_enc.rar") geheim.txt
    & $Rar a -r -idq -ma5 -m0 -v30k (Join-Path $here "winrar5_vol.rar") @plain
} finally {
    Pop-Location
}
Get-ChildItem $here -Filter *.rar | Select-Object Name, Length
