# Packs the built servera.exe into an MSIX. Run `npx tauri build` first.
#
# Without -Unvirtualized this is the Microsoft Store package: left unsigned,
# because the Store signs it. Identity values come from Partner Center
# (Product management > Product identity).
param(
    [string]$IdentityName = $env:MSIX_IDENTITY_NAME,
    [string]$Publisher = $env:MSIX_PUBLISHER,
    [string]$PublisherDisplayName = $env:MSIX_PUBLISHER_DISPLAY_NAME,
    [int]$Revision = 0,      # the Store requires 0
    [switch]$Unvirtualized,  # sideloaded builds only: keep %APPDATA% writes in the real folder
    [string]$OutDir
)
$ErrorActionPreference = 'Stop'

$app = Split-Path $PSScriptRoot -Parent
if (-not $OutDir) { $OutDir = Join-Path $PSScriptRoot 'out' }
if (-not $IdentityName) { $IdentityName = 'Servera.Unassigned' }
if (-not $Publisher) { $Publisher = 'CN=Unassigned' }
if (-not $PublisherDisplayName) { $PublisherDisplayName = 'Unassigned' }

$exe = Join-Path $app 'src-tauri\target\release\servera.exe'
if (-not (Test-Path $exe)) { throw "Missing $exe. Run 'npx tauri build' first." }
$version = (Get-Content (Join-Path $app 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version
$packageVersion = "$version.$Revision"

$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $sdk) { throw 'makeappx.exe not found. Install the Windows SDK.' }
$bin = $sdk.DirectoryName

$stage = Join-Path $OutDir 'stage'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'Assets') | Out-Null
Copy-Item $exe $stage

# Tile images are resized from icon.png. The Square*.png and StoreLogo.png files
# beside it are Tauri's placeholder logo.
$tiles = @{
    'StoreLogo.png'                   = 50
    'StoreLogo.scale-200.png'         = 100
    'Square44x44Logo.png'             = 44
    'Square44x44Logo.scale-200.png'   = 88
    'Square150x150Logo.png'           = 150
    'Square150x150Logo.scale-200.png' = 300
}
# The taskbar uses these; without "unplated" it draws the icon on a coloured square.
foreach ($size in 16, 24, 32, 44, 48, 256) {
    $tiles["Square44x44Logo.targetsize-${size}_altform-unplated.png"] = $size
}
Add-Type -AssemblyName System.Drawing
$source = [Drawing.Image]::FromFile((Join-Path $app 'src-tauri\icons\icon.png'))
foreach ($name in $tiles.Keys) {
    $size = $tiles[$name]
    $scale = $size / [Math]::Max($source.Width, $source.Height)
    $width = [int]($source.Width * $scale)
    $height = [int]($source.Height * $scale)
    $bitmap = New-Object Drawing.Bitmap $size, $size
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    $graphics.InterpolationMode = 'HighQualityBicubic'
    $graphics.PixelOffsetMode = 'HighQuality'
    $graphics.DrawImage($source, [int](($size - $width) / 2), [int](($size - $height) / 2), $width, $height)
    $bitmap.Save((Join-Path $stage "Assets\$name"), [Drawing.Imaging.ImageFormat]::Png)
    $graphics.Dispose()
    $bitmap.Dispose()
}
$source.Dispose()

$virtualization = ''
$capabilities = ''
if ($Unvirtualized) {
    $virtualization = '<desktop6:FileSystemWriteVirtualization>disabled</desktop6:FileSystemWriteVirtualization>'
    $capabilities = '<rescap:Capability Name="unvirtualizedResources" />'
}
$values = @{
    IdentityName         = $IdentityName
    Publisher            = $Publisher
    PublisherDisplayName = $PublisherDisplayName
    Version              = $packageVersion
}
$manifest = Get-Content (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw
foreach ($key in $values.Keys) {
    $manifest = $manifest.Replace("{{$key}}", [Security.SecurityElement]::Escape($values[$key]))
}
$manifest = $manifest.Replace('{{Virtualization}}', $virtualization).Replace('{{Capabilities}}', $capabilities)
Set-Content (Join-Path $stage 'AppxManifest.xml') $manifest -Encoding UTF8

$priConfig = Join-Path $OutDir 'priconfig.xml'
& "$bin\makepri.exe" createconfig /cf $priConfig /dq en-US /o | Out-Null
if ($LASTEXITCODE) { throw 'makepri createconfig failed' }
& "$bin\makepri.exe" new /pr $stage /cf $priConfig /mn (Join-Path $stage 'AppxManifest.xml') /of (Join-Path $stage 'resources.pri') /o | Out-Null
if ($LASTEXITCODE) { throw 'makepri new failed' }

$msix = Join-Path $OutDir "Servera_${packageVersion}_x64.msix"
$log = & "$bin\makeappx.exe" pack /d $stage /p $msix /o
if ($LASTEXITCODE) { $log | Write-Host; throw 'makeappx pack failed' }

Remove-Item $stage -Recurse -Force
Remove-Item $priConfig
Write-Host "Packed $msix"
$msix
