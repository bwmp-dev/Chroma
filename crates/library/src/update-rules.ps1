function Get-PackageProperties($Path) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($Path, 0)
    $view = $db.OpenView('SELECT Property,Value FROM Property')
    [void]$view.Execute()
    $props = @{}
    while ($row = $view.Fetch()) { $props[$row.StringData(1)] = $row.StringData(2) }
    [void]$view.Close()
    $props
}

function Test-PackageProduct($Properties, $Name, $UpgradeCode, $Version) {
    return $Properties.UpgradeCode -eq $UpgradeCode -and $Properties.ProductName -eq $Name -and
        $Properties.ProductVersion -eq $Version -and !$Properties.ALLUSERS
}

# Chroma and Chroma Native have programs of the same names, so only those of this installation count.
function Find-InstalledProcess($Processes, $Folder, $ExceptId) {
    $Processes | Where-Object { $_.Id -ne $ExceptId -and $_.Path -and (Split-Path -LiteralPath $_.Path) -eq $Folder }
}
