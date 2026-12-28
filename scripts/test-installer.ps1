param(
    [Parameter(Mandatory)]
    [version]$PreviousVersion
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$version = [version](Select-String -LiteralPath "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
if ($PreviousVersion -ge $version) { throw 'Supply an earlier Chroma version.' }
$previous = "$root\target\Chroma-$PreviousVersion-windows-x64.msi"
$current = "$root\target\Chroma-$version-windows-x64"
$folder = Join-Path $env:LOCALAPPDATA 'Programs\Chroma'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Chroma.lnk'
$installer = New-Object -ComObject WindowsInstaller.Installer
$upgradeCode = '{EF7EB04C-8291-4B81-8D85-0FA5FD583563}'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

function Test-ChromaStartup {
    (Test-Path -LiteralPath $run) -and (Get-ItemProperty -LiteralPath $run).PSObject.Properties['Chroma']
}

function Assert-CleanProfile {
    if (@($installer.RelatedProducts($upgradeCode)).Count -or
        (Get-Process -Name chroma,chroma-service,chroma-overlay,chroma-ctl -ErrorAction SilentlyContinue) -or
        (Test-Path -LiteralPath $folder,$shortcut,'HKCU:\Software\Chroma\Installer','HKCU:\Software\Classes\AppUserModelId\Chroma.Recorder' | Where-Object { $_ }) -or
        (Test-ChromaStartup)) {
        throw 'Installer checks require a clean Windows account without a Chroma installation, shortcut, registration or running process.'
    }
}

function Get-ProductCode([string]$Path, [version]$Expected) {
    $db = $installer.OpenDatabase($Path, 0)
    $view = $db.OpenView('SELECT Property,Value FROM Property')
    [void]$view.Execute()
    $props = @{}
    while ($row = $view.Fetch()) { $props[$row.StringData(1)] = $row.StringData(2) }
    [void]$view.Close()
    if ($props.ProductName -ne 'Chroma' -or $props.UpgradeCode -ne $upgradeCode -or
        $props.ProductVersion -ne "$Expected" -or $props.ALLUSERS -or !$props.ProductCode) {
        throw "Unexpected installer identity or scope in $Path"
    }
    $props.ProductCode
}

function Invoke-Msi([string]$Action, [string]$Package, [int]$Expected = 0) {
    $arguments = "$Action ""$Package"" /qn /norestart"
    if ($Expected) { $arguments += " /l*v ""$temp\downgrade.log""" }
    $process = Start-Process "$env:SystemRoot\System32\msiexec.exe" -ArgumentList $arguments -PassThru -Wait
    if ($process.ExitCode -ne $Expected) { throw "$Action $Package returned $($process.ExitCode), expected $Expected." }
}

function Assert-Upgraded {
    $products = @($installer.RelatedProducts($upgradeCode))
    if ($products.Count -ne 1 -or $products[0] -ne $newCode -or $installer.ProductState($newCode) -ne 5) {
        throw 'Expected only the new version to be installed.'
    }
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
    if ($link.TargetPath -ne "$folder\chroma.exe") { throw 'Incorrect Start menu target.' }
    foreach ($file in $payload) {
        if ((Get-FileHash -LiteralPath "$folder\$($file.Name)").Hash -ne (Get-FileHash -LiteralPath $file.FullName).Hash) {
            throw "Installer differs from portable package for $($file.Name)."
        }
    }
    if (Test-ChromaStartup) { throw 'Unexpected startup registration.' }
}

Assert-CleanProfile
$oldCode = Get-ProductCode $previous $PreviousVersion
$newCode = Get-ProductCode "$current.msi" $version
if ($oldCode -eq $newCode) { throw 'The upgrade must have a distinct product code.' }
if ($installer.ProductState($newCode) -ne -1 -or $installer.ProductState($oldCode) -ne -1) { throw 'Product already registered.' }
$tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).Path.TrimEnd('\')
$temp = Join-Path $tempRoot "chroma-msi-$([guid]::NewGuid().ToString('N'))"
try {
    Expand-Archive -LiteralPath "$current.zip" -DestinationPath $temp
    $payload = @(Get-ChildItem -LiteralPath $temp -File)
    if ($payload.Count -ne 5) { throw 'Unexpected portable payload.' }
    Invoke-Msi /i $previous
    if ($installer.ProductState($oldCode) -ne 5) { throw 'Previous version did not install.' }
    Invoke-Msi /i "$current.msi"
    Assert-Upgraded
    "Upgraded $PreviousVersion to $version and verified files and shortcut."
    Invoke-Msi /i $previous 1603
    if (!(Select-String -LiteralPath "$temp\downgrade.log" -SimpleMatch 'A newer version of Chroma is already installed' -Quiet)) {
        throw 'The previous installer failed for an unexpected reason.'
    }
    Assert-Upgraded
    'Downgrade rejected.'
    Invoke-Msi /fa $newCode
    Assert-Upgraded
    'Repair passed.'
}
finally {
    foreach ($code in $newCode,$oldCode) {
        if ($installer.ProductState($code) -eq 5) { Invoke-Msi /x $code }
    }
    if ((Test-Path -LiteralPath $temp) -and (Split-Path (Resolve-Path -LiteralPath $temp).Path -Parent) -eq $tempRoot -and
        (Split-Path $temp -Leaf) -match '^chroma-msi-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $temp -Recurse -Force
    }
}
Assert-CleanProfile
'Uninstall passed.'
