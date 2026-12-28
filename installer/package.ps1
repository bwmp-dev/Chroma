param(
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version
)

$ErrorActionPreference = 'Stop'
$name = "Chroma-$Version-windows-x64"
$payload = 'chroma.exe', 'chroma-service.exe', 'chroma-overlay.exe', 'chroma-ctl.exe', 'chroma.png' |
    ForEach-Object { (Get-Item -LiteralPath (Join-Path $Directory $_)).FullName }

Push-Location -LiteralPath (Split-Path $PSScriptRoot)
try {
    dotnet tool restore
    if ($LASTEXITCODE) { throw 'Could not restore WiX.' }
    dotnet tool run wix build installer\Chroma.wxs -arch x64 -d "Version=$Version" -d "BinDir=$Directory" -o "$Directory\$name.msi"
    if ($LASTEXITCODE) { throw 'WiX build failed.' }
    Compress-Archive -LiteralPath $payload -DestinationPath "$Directory\$name.zip"
} finally {
    Pop-Location
}
