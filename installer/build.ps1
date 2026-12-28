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
    cargo build --release --locked --workspace --exclude chroma-native --bins
    if ($LASTEXITCODE) { throw 'Chroma release build failed.' }
    cargo build --release --locked -p chroma-media --example check-capture
    if ($LASTEXITCODE) { throw 'Could not build the native capture check.' }
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
    $name = "Chroma-$version-windows-x64"
    $bin = Join-Path $root 'target\release'
    $stage = New-Item -Type Directory -Path (Join-Path $root "target\package-$([guid]::NewGuid().ToString('N'))")
    $dir = $stage.FullName
    $files = 'chroma.exe', 'chroma-service.exe', 'chroma-overlay.exe', 'chroma-ctl.exe'
    foreach ($file in $files) {
        $copy = Copy-Item -LiteralPath "$bin\$file" -Destination $dir -PassThru
        if ($signing) { Sign-ChromaFile $copy.FullName }
    }
    Copy-Item -LiteralPath "$root\assets\chroma.png" -Destination $bin -Force
    Copy-Item -LiteralPath "$bin\chroma.png" -Destination $dir
    $payload = ($files + 'chroma.png') | ForEach-Object { Join-Path $dir $_ }

    & "$PSScriptRoot\package.ps1" -Directory $dir -Version $version
    if ($signing) { Sign-ChromaFile "$dir\$name.msi" }
    $decoder = Copy-Item -LiteralPath "$bin\examples\check-capture.exe" -Destination $dir -PassThru
    if ($signing) { Sign-ChromaFile $decoder.FullName }
    $checks = $payload + @($decoder.FullName, "$root\scripts\test-windows.ps1")
    Compress-Archive -LiteralPath $checks -DestinationPath "$dir\$name-check.zip"

    $artifacts = "$dir\$name.msi", "$dir\$name.zip", "$dir\$name-check.zip"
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
