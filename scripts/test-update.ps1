param([string]$ChromaPackage, [string]$NativePackage)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\crates\library\src\update-rules.ps1"

$products = @(
    @{ Name = 'Chroma'; Code = '{EF7EB04C-8291-4B81-8D85-0FA5FD583563}'; Package = $ChromaPackage }
    @{ Name = 'Chroma Native'; Code = '{3550B9B2-74D2-44FC-A89D-BBB01F176D91}'; Package = $NativePackage }
)
$programs = Join-Path $env:LOCALAPPDATA 'Programs'
$processes = @(
    [pscustomobject]@{ Id = 1; Name = 'chroma'; Path = "$programs\Chroma\chroma.exe" }
    [pscustomobject]@{ Id = 2; Name = 'chroma-service'; Path = "$programs\Chroma\chroma-service.exe" }
    [pscustomobject]@{ Id = 3; Name = 'chroma'; Path = "$programs\Chroma Native\chroma.exe" }
    [pscustomobject]@{ Id = 4; Name = 'chroma-service'; Path = "$programs\Chroma Native\chroma-service.exe" }
    [pscustomobject]@{ Id = 5; Name = 'chroma-service'; Path = $null }
)
$expected = @{ 'Chroma' = 1, 2; 'Chroma Native' = 3, 4 }
foreach ($product in $products) {
    $manager, $recorder = $expected[$product.Name]
    $found = @(Find-InstalledProcess $processes "$programs\$($product.Name)" $manager)
    if ($found.Count -ne 1 -or $found[0].Id -ne $recorder) { throw "Expected only the recorder of $($product.Name)." }
    foreach ($other in $products) {
        $package = @{ ProductName = $other.Name; UpgradeCode = $other.Code; ProductVersion = '1.2.3' }
        if ($other.Package) {
            $package = Get-PackageProperties (Resolve-Path -LiteralPath $other.Package).Path
            if (!$package.ProductVersion) { throw "Could not read $($other.Package)." }
        }
        $accepted = Test-PackageProduct $package $product.Name $product.Code $package.ProductVersion
        if ($accepted -ne ($product.Name -eq $other.Name)) { throw "$($product.Name) judged the installer of $($other.Name) wrongly." }
        if (Test-PackageProduct $package $product.Name $product.Code '9.9.9') { throw 'Accepted another version.' }
    }
}
'Update checks passed: each app sees only its own recorder and installer.'
