# Builds Servera, packs it as an MSIX, signs it with a certificate made on this
# PC and installs it for the current user. The first run asks for admin once, to
# trust that certificate for app packages. It is not trusted on any other PC.
#
# Uninstall:   Get-AppxPackage com.servera.smartdesk | Remove-AppxPackage
# Drop trust:  (as admin) Remove-Item Cert:\LocalMachine\TrustedPeople\<thumbprint>
param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'

$identity = 'com.servera.smartdesk'
$subject = 'CN=Servera Local'
$app = Split-Path $PSScriptRoot -Parent
$out = Join-Path $PSScriptRoot 'out'

if (-not $SkipBuild) {
    Push-Location $app
    try {
        & npx.cmd tauri build --no-bundle
        if ($LASTEXITCODE) { throw 'tauri build failed' }
    } finally { Pop-Location }
}

# Windows refuses a different package under a version that is already installed.
$version = (Get-Content (Join-Path $app 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version
$revision = 0
$installed = Get-AppxPackage -Name $identity
if ($installed) {
    $current = [version]$installed.Version
    if ("$($current.Major).$($current.Minor).$($current.Build)" -eq $version) { $revision = $current.Revision + 1 }
}

New-Item -ItemType Directory -Force $out | Out-Null
$msix = & (Join-Path $PSScriptRoot 'pack.ps1') -IdentityName $identity -Publisher $subject `
    -PublisherDisplayName 'Servera (local build)' -Revision $revision -Unvirtualized -OutDir $out |
    Select-Object -Last 1

$cert = Get-ChildItem Cert:\CurrentUser\My |
    Where-Object { $_.Subject -eq $subject -and $_.NotAfter -gt (Get-Date) -and $_.HasPrivateKey } |
    Sort-Object NotAfter | Select-Object -Last 1
if (-not $cert) {
    # Code signing only, not a CA, and a key that cannot be exported.
    $cert = New-SelfSignedCertificate -Type Custom -Subject $subject -KeyUsage DigitalSignature `
        -KeyExportPolicy NonExportable -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(3) `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
}

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
& $signtool.FullName sign /fd SHA256 /s My /sha1 $cert.Thumbprint $msix
if ($LASTEXITCODE) { throw 'signtool sign failed' }

if (-not (Test-Path "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)")) {
    $cer = Join-Path $out 'servera-local.cer'
    Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    Write-Host 'Approve the admin prompt to trust the local signing certificate.'
    $import = "Import-Certificate -FilePath '$($cer.Replace("'", "''"))' -CertStoreLocation Cert:\LocalMachine\TrustedPeople"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($import))
    Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList '-NoProfile', '-EncodedCommand', $encoded
    if (-not (Test-Path "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)")) {
        throw 'The certificate was not trusted, so the package cannot be installed.'
    }
}

Add-AppxPackage -Path $msix -ForceApplicationShutdown
Get-AppxPackage -Name $identity | Format-List Name, Version, InstallLocation
