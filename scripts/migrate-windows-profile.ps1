# Windows PowerShell 5.1+; run as the same Windows user who used the old app.
# Preview: powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\migrate-windows-profile.ps1
# Apply:   powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\migrate-windows-profile.ps1 -Apply
[CmdletBinding()]
param(
    [switch]$Apply,
    [string]$DataParent = [Environment]::GetFolderPath("ApplicationData"),
    [ValidatePattern("^[a-zA-Z0-9][a-zA-Z0-9.-]{1,127}$")]
    [string]$SourceIdentifier = "com.cameronamer.telegramdrive",
    [ValidatePattern("^[a-zA-Z0-9][a-zA-Z0-9.-]{1,127}$")]
    [string]$DestinationIdentifier = "io.github.wanqiua.telegramdrive"
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0
if ($env:OS -ne "Windows_NT") { throw "This migration requires Windows." }

# Match keyring 3.x: GENERIC target = username.service, blob = UTF-16LE.
# Secrets stay in memory and Windows Credential Manager; never print/export them.
if (-not ("TelegramDriveMigration.Credentials" -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
namespace TelegramDriveMigration {
    public sealed class Secret : IDisposable {
        public byte[] Blob;
        public void Dispose() { if (Blob != null) { Array.Clear(Blob, 0, Blob.Length); Blob = null; } }
    }
    public static class Credentials {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct Credential {
            public uint Flags, Type;
            public string TargetName, Comment;
            public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
            public uint CredentialBlobSize;
            public IntPtr CredentialBlob;
            public uint Persist, AttributeCount;
            public IntPtr Attributes;
            public string TargetAlias, UserName;
        }
        [DllImport("advapi32.dll", EntryPoint = "CredReadW", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool ReadNative(string target, uint type, uint flags, out IntPtr value);
        [DllImport("advapi32.dll", EntryPoint = "CredWriteW", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool WriteNative(ref Credential value, uint flags);
        [DllImport("advapi32.dll", EntryPoint = "CredDeleteW", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool DeleteNative(string target, uint type, uint flags);
        [DllImport("advapi32.dll")] private static extern void CredFree(IntPtr value);
        public static Secret Read(string target) {
            IntPtr ptr;
            if (!ReadNative(target, 1, 0, out ptr)) {
                int error = Marshal.GetLastWin32Error();
                if (error == 1168) return null;
                throw new Win32Exception(error, "Cannot read Windows credential (no secret shown).");
            }
            try {
                var native = (Credential)Marshal.PtrToStructure(ptr, typeof(Credential));
                var blob = new byte[native.CredentialBlobSize];
                if (blob.Length != 0) Marshal.Copy(native.CredentialBlob, blob, 0, blob.Length);
                return new Secret { Blob = blob };
            } finally { CredFree(ptr); }
        }
        public static bool Equal(Secret left, Secret right) {
            if (left == null || right == null) return left == right;
            if (left.Blob.Length != right.Blob.Length) return false;
            int difference = 0;
            for (int i = 0; i < left.Blob.Length; i++) difference |= left.Blob[i] ^ right.Blob[i];
            return difference == 0;
        }
        public static void Write(string target, string user, byte[] blob) {
            IntPtr ptr = Marshal.AllocHGlobal(blob.Length);
            try {
                if (blob.Length != 0) Marshal.Copy(blob, 0, ptr, blob.Length);
                var value = new Credential { Type = 1, TargetName = target, UserName = user,
                    CredentialBlob = ptr, CredentialBlobSize = (uint)blob.Length, Persist = 3 };
                if (!WriteNative(ref value, 0)) throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot write Windows credential (no secret shown).");
            } finally {
                for (int i = 0; i < blob.Length; i++) Marshal.WriteByte(ptr, i, 0);
                Marshal.FreeHGlobal(ptr);
            }
        }
        public static void Delete(string target) {
            if (!DeleteNative(target, 1, 0) && Marshal.GetLastWin32Error() != 1168)
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot remove newly created credential.");
        }
    }
}
'@
}

function Assert-PlainPath([string]$Path) {
    $node = [IO.Path]::GetFullPath($Path)
    while ($node) {
        if (Test-Path -LiteralPath $node) {
            $item = Get-Item -LiteralPath $node -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing a reparse point in a profile path." }
        }
        $node = [IO.Path]::GetDirectoryName($node)
    }
}
function Get-ProfileTree([string]$Root) {
    Assert-PlainPath $Root
    if (-not (Test-Path -LiteralPath $Root)) { return }
    $pending = [Collections.Generic.Queue[string]]::new()
    $pending.Enqueue($Root)
    while ($pending.Count) {
        foreach ($item in Get-ChildItem -LiteralPath $pending.Dequeue() -Force) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing a reparse point inside a profile." }
            if ($item.PSIsContainer) { $pending.Enqueue($item.FullName) }
            $item
        }
    }
}
function Assert-AppStopped {
    $standardProfiles = $SourceIdentifier -eq "com.cameronamer.telegramdrive" -or $DestinationIdentifier -eq "io.github.wanqiua.telegramdrive"
    $running = @(Get-CimInstance Win32_Process | Where-Object {
        ($standardProfiles -and ($_.Name -match "^(app|telegram[ -]?drive|Drive for Telegram.*)\.exe$" -or
            ($_.ExecutablePath -and $_.ExecutablePath -match "[\\/](Telegram Drive|Drive for Telegram - Wanqiua)[\\/]"))) -or
        ($_.ExecutablePath -and ($_.ExecutablePath -like "*\$SourceIdentifier\*" -or $_.ExecutablePath -like "*\$DestinationIdentifier\*"))
    })
    if ($running.Count) { throw "The application is running. Exit both versions, including their tray icons, then run this script again." }
}
function Open-ProfileFiles($Items) {
    foreach ($item in $Items) {
        if (-not $item.PSIsContainer) {
            try { $stream = [IO.File]::Open($item.FullName, "Open", "Read", "None") }
            catch { throw "A profile file is locked or in use. Exit both applications and retry. No profile was replaced." }
            $record = [PSCustomObject]@{ Path = $item.FullName; Stream = $stream }
            $heldFiles.Add($record)
            $record
        }
    }
}
function New-PrivateDirectory([string]$Path) {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    $userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    foreach ($sid in @($userSid, [Security.Principal.SecurityIdentifier]::new("S-1-5-18"))) {
        $rule = [Security.AccessControl.FileSystemAccessRule]::new($sid, "FullControl", "ContainerInherit,ObjectInherit", "None", "Allow")
        $acl.AddAccessRule($rule)
    }
    # Create with the restrictive ACL from the start (also supported by PS 7).
    $info = [IO.DirectoryInfo]::new($Path)
    if ($PSVersionTable.PSVersion.Major -lt 6) { $info.Create($acl) }
    else { [IO.FileSystemAclExtensions]::Create($info, $acl) }
}
function Get-StreamHash($Stream) {
    $hash = [Security.Cryptography.SHA256]::Create()
    try { $Stream.Position = 0; return [BitConverter]::ToString($hash.ComputeHash($Stream)).Replace("-", "").ToLowerInvariant() }
    finally { $hash.Dispose(); $Stream.Position = 0 }
}

$heldFiles = [Collections.Generic.List[object]]::new()
$secrets = [Collections.Generic.List[object]]::new()
$createdCredentials = [Collections.Generic.List[string]]::new()
$transaction = $null
$targetMoved = $false
$installed = $false
$committed = $false
try {
    if ($SourceIdentifier -eq $DestinationIdentifier) { throw "Source and destination must be different application identifiers." }
    $parent = [IO.Path]::GetFullPath($DataParent)
    if (-not (Test-Path -LiteralPath $parent -PathType Container)) { throw "Application data parent directory does not exist." }
    Assert-PlainPath $parent
    $source = Join-Path $parent $SourceIdentifier
    $destination = Join-Path $parent $DestinationIdentifier
    $markerName = "windows-profile-migration.v1.json"
    Assert-AppStopped
    if (-not (Test-Path -LiteralPath $source -PathType Container)) { throw "Old application profile does not exist: $source" }
    $sourceItems = @(Get-ProfileTree $source)
    $destinationItems = @(Get-ProfileTree $destination)
    $marker = Join-Path $destination $markerName
    if (Test-Path -LiteralPath $marker -PathType Leaf) {
        $previous = Get-Content -LiteralPath $marker -Raw | ConvertFrom-Json
        if ($previous.source_identifier -eq $SourceIdentifier -and $previous.destination_identifier -eq $DestinationIdentifier -and $previous.complete -eq $true) {
            Write-Output "Previously migrated. Existing installation data and credentials have been retained."
            return
        }
        throw "Destination has an unrecognized migration record; no files were changed."
    }
    if (@($destinationItems | Where-Object { $_.Name -eq "profiles.json" -or $_.Name -eq "telegram.session" -or $_.Name -eq "vault.v2" }).Count) {
        throw "Destination already contains account or encryption data. Migration refuses to overwrite it."
    }
    if (Test-Path -LiteralPath (Join-Path $source $markerName)) { throw "Source already has a migration record; choose the original profile." }
    $sourceFiles = @(Open-ProfileFiles $sourceItems)
    $targetFiles = @(Open-ProfileFiles $destinationItems)
    $indexPath = Join-Path $source "profiles.json"
    $accounts = @("api-hash-v1")
    $sessionRelative = "telegram.session"
    $savedApiId = 0
    if (Test-Path -LiteralPath $indexPath) {
        # Read through the exclusive handle, never reopen a locked file.
        $indexRecord = $sourceFiles | Where-Object { $_.Path -eq $indexPath }
        $reader = [IO.StreamReader]::new($indexRecord.Stream, [Text.Encoding]::UTF8, $true, 1024, $true)
        try { $store = $reader.ReadToEnd() | ConvertFrom-Json }
        catch { throw "Old profile index is unreadable; no profile contents were printed." }
        finally { $reader.Dispose(); $indexRecord.Stream.Position = 0 }
        $active = @($store.profiles | Where-Object { $_.owner_id -eq $store.active_owner })
        if ($active.Count -ne 1 -or @($store.profiles).Count -gt 5) { throw "Old profile index is invalid; no files were changed." }
        foreach ($profile in $store.profiles) {
            $owner = [string]$profile.owner_id
            if ($owner -notmatch "^[1-9][0-9]{0,11}$") { throw "Old profile index has an invalid account identifier." }
            $expected = if ($profile.owner_id -eq $store.primary_owner) { "telegram.session" } else { "profiles/$owner/telegram.session" }
            if ($profile.session_rel_path -ne $expected) { throw "Old profile index has an unsupported session path." }
            if ($profile.owner_id -ne $store.primary_owner) { $accounts += "api-hash-v2-$owner" }
        }
        $sessionRelative = $active[0].session_rel_path
        $savedApiId = $active[0].api_id
    }
    if (-not $savedApiId) {
        $configPath = Join-Path $source "config.json"
        $configRecord = $sourceFiles | Where-Object { $_.Path -eq $configPath }
        if ($configRecord) {
            $reader = [IO.StreamReader]::new($configRecord.Stream, [Text.Encoding]::UTF8, $true, 1024, $true)
            try { $config = $reader.ReadToEnd() | ConvertFrom-Json; $savedApiId = $config.api_id }
            catch { throw "Old configuration is unreadable or has no API ID; no profile contents were printed." }
            finally { $reader.Dispose(); $configRecord.Stream.Position = 0 }
        }
    }
    if ([string]$savedApiId -notmatch "^[1-9][0-9]*$" -or [long]$savedApiId -gt 2147483647) { throw "No valid saved API ID was found in the old profile." }
    $activeSession = Join-Path $source $sessionRelative
    if (-not @($sourceFiles | Where-Object { $_.Path -eq $activeSession -and $_.Stream.Length -gt 0 }).Count) {
        throw "The old active account has no saved session. Migration cannot restore a login."
    }
    $credentialPlan = [Collections.Generic.List[object]]::new()
    $pairs = @($accounts | ForEach-Object { [PSCustomObject]@{ Account = $_; Service = "telegram-api" } })
    $pairs += [PSCustomObject]@{ Account = "proxy-password-v1"; Service = "proxy" }
    foreach ($pair in $pairs) {
        $oldTarget = "$($pair.Account).$SourceIdentifier.$($pair.Service)"
        $newTarget = "$($pair.Account).$DestinationIdentifier.$($pair.Service)"
        $oldSecret = [TelegramDriveMigration.Credentials]::Read($oldTarget)
        if ($oldSecret) { $secrets.Add($oldSecret) }
        $newSecret = [TelegramDriveMigration.Credentials]::Read($newTarget)
        if ($newSecret) { $secrets.Add($newSecret) }
        if ($newSecret -and (-not $oldSecret -or -not [TelegramDriveMigration.Credentials]::Equal($oldSecret, $newSecret))) {
            throw "Windows credential conflict. Existing installation credentials were not changed."
        }
        if ($oldSecret -and -not $newSecret) {
            $credentialPlan.Add([PSCustomObject]@{ Target = $newTarget; Account = $pair.Account; Secret = $oldSecret })
        }
    }
    Write-Output "Source: $source"
    Write-Output "Destination: $destination"
    Write-Output "Profile files: $($sourceFiles.Count); secure credentials to copy: $($credentialPlan.Count)."
    if (-not $Apply) {
        Write-Output "PREVIEW ONLY. No profile or credential changes. Add -Apply to migrate."
        return
    }
    $transaction = Join-Path $parent ("telegram-drive-migration-" + (Get-Date -Format "yyyyMMdd-HHmmss") + "-" + [Guid]::NewGuid().ToString("N"))
    New-PrivateDirectory $transaction
    $stage = Join-Path $transaction "staged-profile"
    $backup = Join-Path $transaction "previous-profile"
    New-PrivateDirectory $stage
    foreach ($item in $sourceItems | Where-Object { $_.PSIsContainer }) {
        $relative = $item.FullName.Substring($source.Length + 1)
        [IO.Directory]::CreateDirectory((Join-Path $stage $relative)) | Out-Null
    }
    $copied = [Collections.Generic.List[object]]::new()
    foreach ($file in $sourceFiles) {
        $relative = $file.Path.Substring($source.Length + 1)
        $copyPath = Join-Path $stage $relative
        $output = [IO.File]::Open($copyPath, "CreateNew", "ReadWrite", "None")
        try {
            $file.Stream.Position = 0; $file.Stream.CopyTo($output); $output.Flush($true)
            $originalHash = Get-StreamHash $file.Stream
            if ((Get-StreamHash $output) -ne $originalHash) { throw "Profile copy verification failed. Original data retained." }
            $copied.Add([PSCustomObject]@{ relative_path = $relative; bytes = $output.Length; sha256 = $originalHash })
        } finally { $output.Dispose() }
        [IO.File]::SetLastWriteTimeUtc($copyPath, (Get-Item -LiteralPath $file.Path -Force).LastWriteTimeUtc)
    }
    # Refuse new files/directories appearing while the snapshot is held.
    $after = @(Get-ProfileTree $source | ForEach-Object { $_.FullName } | Sort-Object)
    $before = @($sourceItems | ForEach-Object { $_.FullName } | Sort-Object)
    if (@(Compare-Object $before $after).Count) { throw "Old profile changed during migration. Retry with both applications closed." }
    Assert-AppStopped
    foreach ($plan in $credentialPlan) {
        $existing = [TelegramDriveMigration.Credentials]::Read($plan.Target)
        if ($existing) { $existing.Dispose(); throw "Windows credential changed during migration. No profile was replaced." }
        [TelegramDriveMigration.Credentials]::Write($plan.Target, $plan.Account, $plan.Secret.Blob)
        $createdCredentials.Add($plan.Target)
        $verified = [TelegramDriveMigration.Credentials]::Read($plan.Target)
        try { if (-not [TelegramDriveMigration.Credentials]::Equal($plan.Secret, $verified)) { throw "Windows credential copy verification failed." } }
        finally { if ($verified) { $verified.Dispose() } }
    }
    $record = [ordered]@{ version = 1; complete = $true; source_identifier = $SourceIdentifier; destination_identifier = $DestinationIdentifier;
        created_at = [DateTime]::UtcNow.ToString("o"); backup_directory = $backup; copied_files = @($copied.ToArray()); new_credential_targets = @($createdCredentials.ToArray()) }
    $json = $record | ConvertTo-Json -Depth 6
    [IO.File]::WriteAllText((Join-Path $stage $markerName), $json, [Text.UTF8Encoding]::new($false))
    # Close only the target handles before the same-volume directory rename.
    foreach ($file in $targetFiles) { $file.Stream.Dispose() }
    Assert-PlainPath $destination
    if (Test-Path -LiteralPath $destination) {
        Move-Item -LiteralPath $destination -Destination $backup
        $targetMoved = $true
    }
    Move-Item -LiteralPath $stage -Destination $destination
    $installed = $true
    [IO.File]::WriteAllText((Join-Path $transaction "migration-report.json"), $json, [Text.UTF8Encoding]::new($false))
    $committed = $true
    Write-Output "MIGRATION COMPLETE. Original profile retained; all copied file hashes and new credentials verified."
    Write-Output "Backup/report: $transaction"
    Write-Output "Start the installed application. Telegram still needs to verify that the saved session is valid."
} catch {
    $failure = $_
    $recoveryErrors = [Collections.Generic.List[string]]::new()
    if (-not $committed) {
        # Preserve every failed copy; restore the prior directory without deleting it.
        try {
            if ($installed) { Move-Item -LiteralPath $destination -Destination (Join-Path $transaction "failed-profile") }
            if ($targetMoved) { Move-Item -LiteralPath $backup -Destination $destination }
        } catch { $recoveryErrors.Add("The previous profile could not be restored automatically; it remains in the backup directory.") }
        foreach ($target in $createdCredentials) {
            try { [TelegramDriveMigration.Credentials]::Delete($target) }
            catch { $recoveryErrors.Add("A newly created Windows credential could not be removed automatically.") }
        }
    }
    if ($transaction) { Write-Warning "Migration did not complete. Retained snapshot/report directory: $transaction" }
    foreach ($message in $recoveryErrors) { Write-Warning $message }
    throw $failure
} finally {
    foreach ($file in $heldFiles) { $file.Stream.Dispose() }
    foreach ($secret in $secrets) { $secret.Dispose() }
}
