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

function Get-MsiFileCount([string]$Path) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($Path, 0)
    $view = $db.OpenView('SELECT File FROM File')
    try {
        [void]$view.Execute()
        $count = 0
        while ($view.Fetch()) { $count++ }
        [void]$view.Close()
        $count
    }
    finally {
        # An open database would block signing the file.
        $view, $db, $installer | ForEach-Object { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($_) }
    }
}

Push-Location -LiteralPath $root
$stage = $null
try {
    $metadata = cargo metadata --locked --format-version 1
    if ($LASTEXITCODE) { throw 'Could not read the locked dependencies.' }
    $setup = @(($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'windows-reactor-setup')
    $licensed = '0.101.0'
    if ("$($setup.version)" -ne $licensed) {
        throw "installer\licenses is for windows-reactor-setup $licensed, but $($setup.version) is locked. Replace the files with those of its Microsoft packages, then change the version here."
    }

    # A separate target directory, because every DLL beside the program is packaged.
    cargo build --release --locked --target-dir target\native -p chroma-native -p chroma-service -p chroma-overlay -p chroma-ctl --bins
    if ($LASTEXITCODE) { throw 'Chroma Native release build failed.' }
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
    $name = "Chroma-Native-$version-windows-x64"
    $bin = Join-Path $root 'target\native\release'
    $stage = New-Item -Type Directory -Path (Join-Path $root "target\package-$([guid]::NewGuid().ToString('N'))")
    $dir = $stage.FullName
    $app = (New-Item -Type Directory -Path "$dir\app").FullName
    # The recorder's tray menu opens chroma.exe in its own folder.
    Copy-Item -LiteralPath "$bin\chroma-native.exe" -Destination "$app\chroma.exe"
    foreach ($file in 'chroma-service.exe', 'chroma-overlay.exe', 'chroma-ctl.exe') {
        Copy-Item -LiteralPath "$bin\$file" -Destination $app
    }
    if ($signing) { Get-ChildItem -LiteralPath $app -Filter *.exe | ForEach-Object { Sign-ChromaFile $_.FullName } }
    Copy-Item -LiteralPath "$root\assets\chroma.png" -Destination $app
    & "$PSScriptRoot\runtime.ps1" -BuildDir $bin -Destination $app -SetupDir (Split-Path $setup.manifest_path)

    dotnet tool restore
    if ($LASTEXITCODE) { throw 'Could not restore WiX.' }
    dotnet tool run wix build installer\ChromaNative.wxs -arch x64 -d "Version=$version" -d "BinDir=$app" -o "$dir\$name.msi"
    if ($LASTEXITCODE) { throw 'WiX build failed.' }
    $staged = @(Get-ChildItem -LiteralPath $app -Recurse -File).Count
    $packed = Get-MsiFileCount "$dir\$name.msi"
    if ($packed -ne $staged) { throw "The MSI holds $packed files, but $staged are staged for the ZIP. Update installer\ChromaNative.wxs." }
    if ($signing) { Sign-ChromaFile "$dir\$name.msi" }
    Compress-Archive -Path "$app\*" -DestinationPath "$dir\$name.zip"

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
