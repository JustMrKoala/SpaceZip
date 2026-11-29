# Packs installer\sparse\content into installer\sparse\SpaceZip.msix with
# makeappx from the Windows SDK and signs it with signtool. The .msix is kept in
# the repository and embedded in spacezip.exe, so this is only needed after
# changing the manifest or the logo.
#
# Windows refuses an unsigned package that declares an app, and the Windows 11
# context menu needs one. So the package is signed with a self-signed
# certificate "CN=SpaceZip" from Cert:\CurrentUser\My on this computer; it is
# made here the first time (the private key cannot be exported). Its public
# part goes to installer\sparse\SpaceZip.cer, which Setup.exe adds to the
# trusted people of the computer once (one UAC prompt).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$subject = 'CN=SpaceZip'

function Find-SdkTool([string]$name) {
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    $tool = Get-ChildItem $kits -Recurse -Filter $name |
        Where-Object { $_.FullName -match '\\x64\\' } |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $tool) { throw "$name niet gevonden; installeer de Windows SDK." }
    $tool.FullName
}

$cert = Get-ChildItem Cert:\CurrentUser\My |
    Where-Object { $_.Subject -eq $subject -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date).AddDays(30) } |
    Sort-Object NotAfter -Descending | Select-Object -First 1
if (-not $cert) {
    Write-Host "Certificaat $subject aanmaken in Cert:\CurrentUser\My"
    $cert = New-SelfSignedCertificate -Type Custom -Subject $subject -FriendlyName 'SpaceZip pakketondertekening' `
        -KeyUsage DigitalSignature -KeyExportPolicy NonExportable -CertStoreLocation Cert:\CurrentUser\My `
        -NotAfter (Get-Date).AddYears(10) `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
}

$content = Join-Path $root 'installer\sparse\content'
$out = Join-Path $root 'installer\sparse\SpaceZip.msix'
& (Find-SdkTool 'makeappx.exe') pack /o /nv /d $content /p $out
if ($LASTEXITCODE -ne 0) { throw "makeappx faalde ($LASTEXITCODE)" }
& (Find-SdkTool 'signtool.exe') sign /q /fd SHA256 /sha1 $cert.Thumbprint $out
if ($LASTEXITCODE -ne 0) { throw "signtool faalde ($LASTEXITCODE)" }

$cer = Join-Path $root 'installer\sparse\SpaceZip.cer'
Export-Certificate -Cert $cert -FilePath $cer -Type CERT | Out-Null
Set-Content -Path (Join-Path $root 'installer\sparse\SpaceZip.thumbprint') -Value $cert.Thumbprint -NoNewline -Encoding ascii
Write-Host "Gemaakt en ondertekend: $out (certificaat $($cert.Thumbprint))"
