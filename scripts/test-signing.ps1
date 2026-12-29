$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\crates\library\src\signing.ps1"

function New-TestSigner([string]$Thumbprint, [string[]]$Usages) {
    $oids = [Security.Cryptography.OidCollection]::new()
    foreach ($id in $Usages) { [void]$oids.Add([Security.Cryptography.Oid]::new($id)) }
    $eku = [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false)
    [pscustomobject]@{ Thumbprint = $Thumbprint; Extensions = @{'2.5.29.37' = $eku} }
}

$codeSigning = '1.3.6.1.5.5.7.3.3'
$public = @($codeSigning, '1.3.6.1.4.1.311.97.1.0')
$profile = '1.3.6.1.4.1.311.97.111.222.333.444'
$other = '1.3.6.1.4.1.311.97.111.222.333.445'
$manager = New-TestSigner 'A' ($public + $profile)
$renewed = New-TestSigner 'B' ($public + $profile)
if (!(Test-ChromaPublisher $manager $renewed)) { throw 'Renewed profile was rejected.' }
foreach ($candidate in @(
    (New-TestSigner 'C' ($public + $other))
    (New-TestSigner 'D' $public)
    (New-TestSigner 'E' @($codeSigning, $profile))
    (New-TestSigner 'F' ($public + $profile + $other))
    (New-TestSigner 'G' @($public[1], $profile))
)) {
    if (Test-ChromaPublisher $manager $candidate) { throw 'Accepted an unrelated or ambiguous publisher.' }
}
$local = New-TestSigner 'H' @($codeSigning)
if (!(Test-ChromaPublisher $local $local) -or (Test-ChromaPublisher $local $manager)) {
    throw 'Local certificate pinning changed.'
}
'Publisher checks passed for profile renewal, unrelated profiles, missing usages, ambiguity and local certificates.'
