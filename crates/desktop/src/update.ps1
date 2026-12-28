$ErrorActionPreference = 'Stop'
$manager = $env:CHROMA_MANAGER
$folder = Split-Path -LiteralPath $manager
if ($manager -ne (Join-Path $env:LOCALAPPDATA 'Programs\Chroma\chroma.exe') -or
    !(Test-Path -LiteralPath 'HKCU:\Software\Chroma\Installer')) { exit 1 }
$publisher = Get-AuthenticodeSignature -LiteralPath $manager
if ($publisher.Status -ne 'Valid') { exit 1 }
if (!$env:CHROMA_PACKAGE) {
    [Console]::WriteLine('SIGNED')
    exit 0
}

function Test-Package($path) {
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $env:CHROMA_DIGEST) { return $false }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or !$signature.TimeStamperCertificate -or
        !(Test-ChromaPublisher $publisher.SignerCertificate $signature.SignerCertificate)) { return $false }
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($path, 0)
    $view = $db.OpenView('SELECT Property,Value FROM Property')
    [void]$view.Execute()
    $props = @{}
    while ($row = $view.Fetch()) { $props[$row.StringData(1)] = $row.StringData(2) }
    [void]$view.Close()
    return $props.UpgradeCode -eq '{EF7EB04C-8291-4B81-8D85-0FA5FD583563}' -and
        $props.ProductName -eq 'Chroma' -and $props.ProductVersion -eq $env:CHROMA_VERSION -and !$props.ALLUSERS
}

function Show-UpdateMessage($message) {
    [void](New-Object -ComObject WScript.Shell).Popup($message, 0, 'Chroma update', 48)
}

$path = [IO.Path]::GetFullPath($env:CHROMA_PACKAGE)
if ([IO.Path]::GetDirectoryName($path) -ne [IO.Path]::GetTempPath().TrimEnd('\') -or
    [IO.Path]::GetFileName($path) -notmatch '^chroma-update-[A-Za-z0-9_-]+\.msi$') { exit 1 }
$approved = $false
# Hold a read-only share from verification through installation so the MSI cannot be replaced.
$lock = [IO.File]::Open($path, 'Open', 'Read', 'Read')
try {
    if (!(Test-Package $path)) { exit 1 }
    $ui = Get-Process -Id $env:CHROMA_PID
    if ($ui.Path -ne $manager) { exit 1 }
    $recorder = $null
    foreach ($app in (Get-Process -Name chroma,chroma-service,chroma-overlay,chroma-ctl -ErrorAction SilentlyContinue)) {
        if ($app.Id -eq $ui.Id -or !$app.Path -or (Split-Path -LiteralPath $app.Path) -ne $folder) { continue }
        if ($app.Name -ne 'chroma-service' -or $recorder) {
            [Console]::WriteLine('BUSY')
            exit 1
        }
        $recorder = $app
    }
    [Console]::WriteLine('READY ' + [int]$recorder.Id)
    if ([Console]::ReadLine() -ne 'install') { exit 1 }
    $approved = $true
    if (!$ui.WaitForExit(15000) -or ($recorder -and !$recorder.WaitForExit(15000))) {
        throw 'Chroma is still running.'
    }
    $argsMsi = '/i ' + [char]34 + $path + [char]34 + ' /passive /norestart MSIRESTARTMANAGERCONTROL=Disable'
    $msi = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\msiexec.exe') -ArgumentList $argsMsi -PassThru -Wait
    if ($msi.ExitCode -eq 3010) {
        Show-UpdateMessage 'Restart Windows to complete the update.'
    } elseif ($msi.ExitCode -ne 0) {
        throw 'Installation failed.'
    }
} catch {
    if ($approved) { Show-UpdateMessage 'Chroma could not finish the update. Close all Chroma processes and try again.' }
} finally {
    $lock.Dispose()
    Remove-Item -LiteralPath $path -ErrorAction Continue
    if ($approved) {
        if ($recorder -and $recorder.HasExited -and (Test-Path -LiteralPath (Join-Path $folder 'chroma-service.exe'))) {
            Start-Process -FilePath (Join-Path $folder 'chroma-service.exe') -WorkingDirectory $folder
        }
        if ($ui.HasExited) { Start-Process -FilePath $manager -WorkingDirectory $folder }
    }
}
