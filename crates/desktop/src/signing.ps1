function Get-ArtifactSigningProfile($Certificate) {
    $usage = $Certificate.Extensions['2.5.29.37'].EnhancedKeyUsages.Value
    # All public profiles share the 1.0 marker. Only the longer profile-specific EKU identifies the signer.
    if ($usage -notcontains '1.3.6.1.4.1.311.97.1.0' -or $usage -notcontains '1.3.6.1.5.5.7.3.3') { return }
    $profiles = @($usage -match '^1\.3\.6\.1\.4\.1\.311\.97\.(?!1\.)(?:[0-9]+\.){3}[0-9]+$')
    if ($profiles.Count -eq 1) { return $profiles[0] }
}

function Test-ChromaPublisher($Current, $Candidate) {
    if (!$Current.Thumbprint -or !$Candidate.Thumbprint) { return $false }
    if ($Current.Thumbprint -eq $Candidate.Thumbprint) { return $true }
    $profile = Get-ArtifactSigningProfile $Current
    return $profile -and $profile -eq (Get-ArtifactSigningProfile $Candidate)
}
