# Bouwt Setup.exe: een zelfuitpakkende installer met spacezip.exe en install.ps1.
# Gebruikt IExpress, dat al in Windows zit (geen extra download nodig).
# Vereist eerst: cargo build --release
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $root "target\release\spacezip.exe"
$script = Join-Path $root "install.ps1"
$outDir = Join-Path $root "target\release"
$target = Join-Path $outDir "Setup.exe"

if (-not (Test-Path $exe)) { throw "Bouw eerst: cargo build --release ($exe ontbreekt)" }

# Staging: IExpress pakt alleen bestanden uit een map in. Die map is een tijdelijke kopie.
$stage = Join-Path $env:TEMP ("spacezip_setup_" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    Copy-Item $exe (Join-Path $stage "spacezip.exe")
    Copy-Item $script (Join-Path $stage "install.ps1")

    $sed = @"
[Version]
Class=IEXPRESS
SEDVersion=3
[Options]
PackagePurpose=InstallApp
ShowInstallProgramWindow=1
HideExtractAnimation=1
UseLongFileName=1
InsideCompressed=0
CAB_FixedSize=0
CAB_ResvCodeSigning=0
RebootMode=N
InstallPrompt=
DisplayLicense=
FinishMessage=SpaceZip is geinstalleerd.
TargetName=$target
FriendlyName=SpaceZip Setup
AppLaunched=powershell.exe -NoProfile -ExecutionPolicy Bypass -File install.ps1
PostInstallCmd=<None>
AdminQuietInstCmd=
UserQuietInstCmd=
SourceFiles=SourceFiles
[Strings]
FILE0=spacezip.exe
FILE1=install.ps1
[SourceFiles]
SourceFiles0=$stage\
[SourceFiles0]
%FILE0%=
%FILE1%=
"@
    $sedPath = Join-Path $stage "setup.sed"
    Set-Content -Path $sedPath -Value $sed -Encoding ascii

    if (Test-Path $target) { Remove-Item -Force $target }
    Push-Location $stage
    try {
        & "$env:WINDIR\System32\iexpress.exe" /N /Q $sedPath | Out-Null
    } finally {
        Pop-Location
    }
    if (-not (Test-Path $target)) { throw "IExpress heeft geen Setup.exe gemaakt." }
    Write-Output "Gemaakt: $target ($((Get-Item $target).Length) bytes)"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
