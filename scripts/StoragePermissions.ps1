function Get-NaruStorageAcl([string]$Path, [switch]$Directory) {
    $item = Get-Item -LiteralPath $Path -Force
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or ($Directory -and !$item.PSIsContainer)) {
        throw "Storage requires ordinary paths: $Path"
    }
    $acl = if ($PSVersionTable.PSEdition -eq 'Core') {
        [IO.FileSystemAclExtensions]::GetAccessControl($item)
    } else { $item.GetAccessControl() }
    $raw = [Security.AccessControl.RawSecurityDescriptor]::new($acl.GetSecurityDescriptorBinaryForm(), 0)
    if ($null -eq $raw.DiscretionaryAcl -or ($raw.DiscretionaryAcl | Where-Object { $_.AceType -notin @('AccessAllowed','AccessDenied') })) {
        throw "Storage permissions cannot be verified: $Path"
    }
    $acl
}

function Assert-NoOtherNaruStorageWriters($Acl,[string]$Path,[int]$Rights,[string[]]$Trusted,[switch]$Direct) {
    foreach ($rule in $Acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $Trusted -and
            (!$Direct -or !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly)) -and
            ($rule.FileSystemRights -band $Rights)) {
            throw "Another account can change storage at $Path ($($rule.IdentityReference.Value))."
        }
    }
}

function Assert-SafeNaruStorageAncestors([string]$Parent,[string[]]$Trusted) {
    # TrustedInstaller can own Windows directories on the path to a storage root.
    $trustedOwners = $Trusted + @('S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $rights = [Security.AccessControl.FileSystemRights]::DeleteSubdirectoriesAndFiles -bor
        [Security.AccessControl.FileSystemRights]::ChangePermissions -bor
        [Security.AccessControl.FileSystemRights]::TakeOwnership -bor 0x10000000
    for ($path = $Parent; $path; $path = [IO.Path]::GetDirectoryName($path)) {
        $acl = Get-NaruStorageAcl $path -Directory
        if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trustedOwners) {
            throw "Storage has an untrusted parent owner: $path"
        }
        # Deletion can be authorized by the object or by FILE_DELETE_CHILD on its parent.
        # A volume root itself cannot be replaced. Creation rights alone on a shared root are safe.
        $pathRights = $rights
        if ($path -ne [IO.Path]::GetPathRoot($path)) { $pathRights = $pathRights -bor [Security.AccessControl.FileSystemRights]::Delete }
        Assert-NoOtherNaruStorageWriters $acl $path $pathRights $Trusted -Direct
    }
}
function Get-NaruStorageKey([string]$Identity) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $bytes = $sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($Identity)) }
    finally { $sha.Dispose() }
    ([BitConverter]::ToString($bytes, 0, 6)).Replace('-', '').ToLowerInvariant()
}
