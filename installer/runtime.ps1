param(
    [Parameter(Mandatory)][string]$BuildDir,
    [Parameter(Mandatory)][string]$Destination,
    # The source of the windows-reactor-setup crate that staged the runtime.
    [Parameter(Mandatory)][string]$SetupDir
)

$ErrorActionPreference = 'Stop'
foreach ($name in 'Microsoft.UI.Xaml\Assets', 'en-us\Microsoft.ui.xaml.dll.mui') {
    if (!(Test-Path -LiteralPath (Join-Path $BuildDir $name))) { throw "The WinUI runtime is incomplete: $name is missing from $BuildDir" }
}
$files = @(Get-ChildItem -LiteralPath $BuildDir -File | Where-Object Extension -in '.dll','.pri')
$expected = @(Get-Content -LiteralPath "$SetupDir\assets\runtime.txt" | ForEach-Object Trim | Where-Object { $_ -match '\.(dll|pri)$' }) +
    'Microsoft.Web.WebView2.Core.dll'
$missing = @($expected | Where-Object { $_ -notin $files.Name })
$extra = @($files.Name | Where-Object { $_ -notin $expected })
if ($missing -or $extra) {
    throw "The WinUI runtime in $BuildDir is not the one windows-reactor-setup lists. Missing: $($missing -join ', '). Unexpected: $($extra -join ', ')."
}

New-Item -ItemType Directory -Path $Destination -Force | Out-Null
$files | Copy-Item -Destination $Destination
foreach ($folder in "$BuildDir\Microsoft.UI.Xaml", "$BuildDir\en-us", "$PSScriptRoot\licenses") {
    Copy-Item -LiteralPath $folder -Destination $Destination -Recurse
}
