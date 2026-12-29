param(
    # The signed programs and the WinUI runtime.
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][string]$Output,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version
)

$ErrorActionPreference = 'Stop'
$name = "Chroma-Native-$Version-windows-x64"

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

Push-Location -LiteralPath (Split-Path $PSScriptRoot)
try {
    Copy-Item -LiteralPath assets\chroma.png -Destination $Directory
    dotnet tool restore
    if ($LASTEXITCODE) { throw 'Could not restore WiX.' }
    dotnet tool run wix build installer\ChromaNative.wxs -arch x64 -d "Version=$Version" -d "BinDir=$Directory" -o "$Output\$name.msi"
    if ($LASTEXITCODE) { throw 'WiX build failed.' }
    $staged = @(Get-ChildItem -LiteralPath $Directory -Recurse -File).Count
    $packed = Get-MsiFileCount "$Output\$name.msi"
    if ($packed -ne $staged) { throw "The MSI holds $packed files, but $staged are staged for the ZIP. Update installer\ChromaNative.wxs." }
    Compress-Archive -Path "$Directory\*" -DestinationPath "$Output\$name.zip"
} finally {
    Pop-Location
}
