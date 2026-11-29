# Benchmark: spacezip (normaal en --consume) tegen 7z x, tar en (voor RAR) WinRAR.
# Zip:  cargo run --release --example genbench -- bench\big.zip
# RAR:  pak big.zip uit naar bench\src en maak bench\big.rar met: Rar.exe a -r -ma5 -m1 ..\big.rar *
param([string]$Archive = "big.zip", [int]$Runs = 2, [int]$Settle = 8)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $root "target\release\spacezip.exe"
$zip = Join-Path $PSScriptRoot $Archive
$ext = [IO.Path]::GetExtension($zip)
$copy = Join-Path $PSScriptRoot ("copy" + $ext)
$out = Join-Path $PSScriptRoot "out"
# De echte exe, niet een shim (anders meet TotalProcessorTime de shim in plaats van 7z).
$seven = if (Test-Path "$env:ProgramFiles\7-Zip\7z.exe") { "$env:ProgramFiles\7-Zip\7z.exe" } else { (Get-Command 7z).Source }
$winrar = "$env:ProgramFiles\WinRAR\Rar.exe"

$cases = [ordered]@{
    "spacezip"           = @($exe, @("-q", $zip, $out))
    "spacezip --consume" = @($exe, @("-q", "--consume", "--yes", $copy, $out))
    "7z x"               = @($seven, @("x", "-y", "-o$out", $zip))
    "tar -xf"            = @("$env:WINDIR\system32\tar.exe", @("-xf", $zip, "-C", $out))
}
if ($ext -eq ".rar" -and (Test-Path $winrar)) {
    $cases["rar x (WinRAR)"] = @($winrar, @("x", "-idq", "-y", $zip, "$out\"))
}

foreach ($name in $cases.Keys) {
    for ($i = 1; $i -le $Runs; $i++) {
        if (Test-Path $out) { Remove-Item -Recurse -Force $out }
        New-Item -ItemType Directory $out | Out-Null
        if ($name -like "*consume*") { Copy-Item $zip $copy }
        Start-Sleep -Seconds $Settle   # laat de schrijfcache van de vorige run leeglopen
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $p = Start-Process -FilePath $cases[$name][0] -ArgumentList $cases[$name][1] -NoNewWindow -PassThru -Wait `
            -RedirectStandardOutput (Join-Path $PSScriptRoot "last_stdout.txt")
        $sw.Stop()
        if ($p.ExitCode -ne 0) { throw "$name gaf exitcode $($p.ExitCode)" }
        $n = (Get-ChildItem -Recurse -File $out).Count
        "{0,-20} run {1}: wand {2,5:N1} s  cpu {3,5:N1} s  ({4} bestanden)" -f $name, $i, $sw.Elapsed.TotalSeconds, $p.TotalProcessorTime.TotalSeconds, $n
        if ($name -like "*consume*") { Get-Content (Join-Path $PSScriptRoot "last_stdout.txt") | Select-String "piek" }
    }
}
Remove-Item -Recurse -Force $out
Remove-Item (Join-Path $PSScriptRoot "last_stdout.txt")
