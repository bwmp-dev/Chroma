param(
    [ValidatePattern('^[A-Fa-f0-9]{40}$')]
    [string]$SigningThumbprint,
    [uri]$TimestampUrl,
    [ValidateNotNullOrEmpty()]
    [string]$ArtifactSigningMetadata
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
. "$root\crates\desktop\src\signing.ps1"
$signing = $SigningThumbprint -or $TimestampUrl -or $ArtifactSigningMetadata
if ($ArtifactSigningMetadata) {
    if ($SigningThumbprint -or $TimestampUrl) { throw 'Choose either Artifact Signing or a local certificate.' }
    $metadata = (Resolve-Path -LiteralPath $ArtifactSigningMetadata).Path
    $settings = Get-Content -LiteralPath $metadata -Raw | ConvertFrom-Json
    if ($settings.Endpoint -notmatch '^https://[a-z0-9]+\.codesigning\.azure\.net/?$' -or
        !$settings.CodeSigningAccountName -or !$settings.CertificateProfileName) {
        throw 'Artifact Signing requires an Azure endpoint, account and certificate profile.'
    }
    $dlib = "$env:LOCALAPPDATA\Programs\ArtifactSigningClient\bin\x64\Azure.CodeSigning.Dlib.dll"
    if (!(Test-Path -LiteralPath $dlib -PathType Leaf)) { throw "Missing Artifact Signing client at $dlib" }
    $signArgs = @('/dlib', $dlib, '/dmdf', $metadata)
    $TimestampUrl = 'http://timestamp.acs.microsoft.com'
} elseif ($signing) {
    if (!$SigningThumbprint -or !$TimestampUrl.IsAbsoluteUri -or $TimestampUrl.Scheme -notin 'http','https') {
        throw 'Signing requires both -SigningThumbprint and an HTTP(S) -TimestampUrl.'
    }
    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
        Where-Object { $_.Thumbprint -eq $SigningThumbprint -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date) -and $_.NotBefore -le (Get-Date) }
    if (!$cert) { throw 'No matching valid code signing certificate with a private key in CurrentUser\My.' }
    $signArgs = @('/sha1', $SigningThumbprint)
}
if ($signing) {
    $signTool = (Get-Command signtool.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (!$signTool) {
        $signTool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
            Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if (!$signTool) { throw 'Install the Windows SDK signing tools or add signtool.exe to PATH.' }
} else {
    Write-Warning 'Building unsigned Windows packages.'
}

$script:releaseProfile = $null
function Sign-ChromaFile([string]$Path) {
    & $signTool sign /fd SHA256 /tr $TimestampUrl.AbsoluteUri /td SHA256 @signArgs $Path
    if ($LASTEXITCODE) { throw "Signing failed for $Path" }
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or !$signature.TimeStamperCertificate) {
        throw "Could not verify the signature and timestamp for $Path"
    }
    if ($ArtifactSigningMetadata) {
        $profile = Get-ArtifactSigningProfile $signature.SignerCertificate
        if (!$profile -or ($script:releaseProfile -and $profile -ne $script:releaseProfile)) {
            throw "Expected the same Azure Public Trust signing profile for all files. Check $Path"
        }
        $script:releaseProfile = $profile
    } elseif ($signature.SignerCertificate.Thumbprint -ne $SigningThumbprint) {
        throw "Unexpected signing certificate for $Path"
    }
}

Push-Location -LiteralPath $root
$stage = $null
try {
    cargo build --release --locked --workspace --bins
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
