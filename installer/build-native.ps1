param(
    [ValidatePattern('^[A-Fa-f0-9]{40}$')]
    [string]$SigningThumbprint,
    [uri]$TimestampUrl,
    [ValidateNotNullOrEmpty()]
    [string]$ArtifactSigningMetadata
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
. "$PSScriptRoot\signing.ps1"

Push-Location -LiteralPath $root
$stage = $null
try {
    $version = (Select-String -Path crates\native\Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
    $name = "Chroma-Native-$version-windows-x64"
    $stage = New-Item -Type Directory -Path (Join-Path $root "target\package-$([guid]::NewGuid().ToString('N'))")
    $dir = $stage.FullName
    $app = "$dir\app"
    & "$PSScriptRoot\stage-native.ps1" -Programs $app -Runtime $app
    if ($signing) { Get-ChildItem -LiteralPath $app -Filter *.exe | ForEach-Object { Sign-ChromaFile $_.FullName } }
    & "$PSScriptRoot\package-native.ps1" -Directory $app -Output $dir -Version $version
    if ($signing) { Sign-ChromaFile "$dir\$name.msi" }

    $artifacts = "$dir\$name.msi", "$dir\$name.zip"
    Get-FileHash -LiteralPath $artifacts -Algorithm SHA256 | ForEach-Object {
        '{0}  {1}' -f $_.Hash.ToLowerInvariant(), (Split-Path -Leaf $_.Path)
    } | Set-Content -LiteralPath "$dir\$name.sha256" -Encoding Ascii
    Copy-Item -LiteralPath ($artifacts + "$dir\$name.sha256") -Destination "$root\target" -Force -PassThru |
        Select-Object FullName, Length
}
finally {
    Pop-Location
    if ($stage -and $stage.Parent.FullName -eq (Join-Path $root 'target') -and $stage.Name -match '^package-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $stage.FullName -Recurse -Force
    }
}
