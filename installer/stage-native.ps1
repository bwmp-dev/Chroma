param(
    # The programs to sign, and the WinUI runtime with its licenses, which Microsoft signed.
    [Parameter(Mandatory)][string]$Programs,
    [Parameter(Mandatory)][string]$Runtime
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Push-Location -LiteralPath $root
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
    $bin = Join-Path $root 'target\native\release'
    New-Item -ItemType Directory -Path $Programs, $Runtime -Force | Out-Null
    # The recorder's tray menu opens chroma.exe in its own folder.
    Copy-Item -LiteralPath "$bin\chroma-native.exe" -Destination "$Programs\chroma.exe"
    foreach ($file in 'chroma-service.exe', 'chroma-overlay.exe', 'chroma-ctl.exe') {
        Copy-Item -LiteralPath "$bin\$file" -Destination $Programs
    }
    & "$PSScriptRoot\runtime.ps1" -BuildDir $bin -Destination $Runtime -SetupDir (Split-Path $setup.manifest_path)
} finally {
    Pop-Location
}
