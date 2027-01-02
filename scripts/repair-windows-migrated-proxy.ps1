# Converts an already migrated "system" route to a manual endpoint supported by
# older Windows distributions. Does not touch sessions, accounts or credentials.
[CmdletBinding()]
param(
    [string]$ProfileRoot = (Join-Path ([Environment]::GetFolderPath("ApplicationData")) "io.github.wanqiua.telegramdrive"),
    [string]$SystemProxyAddress,
    [switch]$Apply
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version 2.0
if ($env:OS -ne "Windows_NT") { throw "This repair requires Windows." }

function Assert-PlainPath([string]$Path) {
    $node = [IO.Path]::GetFullPath($Path)
    while ($node) {
        if (Test-Path -LiteralPath $node) {
            if ((Get-Item -LiteralPath $node -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing a reparse point in a configuration path."
            }
        }
        $node = [IO.Path]::GetDirectoryName($node)
    }
}
function Assert-AppStopped {
    $standard = [IO.Path]::GetFileName($ProfileRoot) -eq "io.github.wanqiua.telegramdrive"
    $running = @(Get-CimInstance Win32_Process | Where-Object {
        ($standard -and $_.Name -match "^(app|telegram[ -]?drive|Drive for Telegram.*)\.exe$") -or
        ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($ProfileRoot + "\", [StringComparison]::OrdinalIgnoreCase))
    })
    if ($running.Count) { throw "The application is running. Exit it, including the tray icon, and retry." }
}
function Resolve-Endpoint([string]$Address) {
    $parts = @($Address.Split(';') | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    $value = $null; $scheme = "http"
    foreach ($key in @("socks", "https", "http")) {
        $selected = @($parts | Where-Object { $_ -match ("^" + $key + "\s*=") })
        if ($selected.Count) {
            $value = ($selected[0] -split '=', 2)[1].Trim()
            if ($key -eq "socks") { $scheme = "socks5" }
            break
        }
    }
    if (-not $value -and $parts.Count -eq 1 -and -not $parts[0].Contains('=')) { $value = $parts[0] }
    if (-not $value) { throw "No static HTTP or SOCKS5 system proxy was found. PAC/WPAD requires an explicit endpoint." }
    if (-not $value.Contains("://")) { $value = $scheme + "://" + $value }
    $uri = $null
    if (-not [Uri]::TryCreate($value, [UriKind]::Absolute, [ref]$uri)) { throw "Invalid system proxy endpoint (address not printed)." }
    if ($uri.Scheme -notin @("http", "https", "socks5") -or -not $uri.Host -or
        $uri.UserInfo -or $uri.Query -or $uri.Fragment -or $uri.AbsolutePath -notin @("", "/")) {
        throw "Unsupported proxy endpoint or embedded credentials (address not printed)."
    }
    $port = $uri.Port
    if ($port -eq -1 -and $uri.Scheme -eq "socks5") { $port = 1080 }
    if ($port -lt 1 -or $port -gt 65535) { throw "Invalid system proxy port." }
    return [PSCustomObject]@{ Type = $uri.Scheme; Host = $uri.Host.Trim('[', ']'); Port = $port }
}
function New-PrivateDirectory([string]$Path) {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @([Security.Principal.WindowsIdentity]::GetCurrent().User, [Security.Principal.SecurityIdentifier]::new("S-1-5-18"))) {
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, "FullControl", "ContainerInherit,ObjectInherit", "None", "Allow"))
    }
    $info = [IO.DirectoryInfo]::new($Path)
    if ($PSVersionTable.PSVersion.Major -lt 6) { $info.Create($acl) }
    else { [IO.FileSystemAclExtensions]::Create($info, $acl) }
}
function Set-Field($Object, [string]$Name, $Value) {
    $Object | Add-Member -MemberType NoteProperty -Name $Name -Value $Value -Force
}

$handles = [Collections.Generic.List[object]]::new()
$replaced = [Collections.Generic.List[object]]::new()
$backup = $null
try {
    $ProfileRoot = [IO.Path]::GetFullPath($ProfileRoot).TrimEnd('\')
    Assert-PlainPath $ProfileRoot
    Assert-AppStopped
    if (-not $SystemProxyAddress) {
        $registry = Get-ItemProperty -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings"
        if (-not $registry.PSObject.Properties["ProxyEnable"] -or $registry.ProxyEnable -ne 1 -or -not $registry.PSObject.Properties["ProxyServer"]) {
            throw "Windows has no enabled static system proxy; provide -SystemProxyAddress explicitly."
        }
        $SystemProxyAddress = $registry.ProxyServer
    }
    $endpoint = Resolve-Endpoint $SystemProxyAddress
    $documents = @{}
    foreach ($name in @("network_settings.json", "settings.json")) {
        $path = Join-Path $ProfileRoot $name
        Assert-PlainPath $path
        try { $handle = [IO.File]::Open($path, "Open", "Read", "None") }
        catch { throw "A required configuration is missing or locked; exit the app and retry." }
        $record = [PSCustomObject]@{ Name = $name; Path = $path; Handle = $handle }
        $handles.Add($record)
        $reader = [IO.StreamReader]::new($handle, [Text.Encoding]::UTF8, $true, 1024, $true)
        try { $documents[$name] = $reader.ReadToEnd() | ConvertFrom-Json }
        catch { throw "Configuration JSON is unreadable; contents were not printed." }
        finally { $reader.Dispose(); $handle.Position = 0 }
    }
    $network = $documents["network_settings.json"]
    $settingsDocument = $documents["settings.json"]
    if (-not $network.PSObject.Properties["proxy"] -or -not $settingsDocument.PSObject.Properties["settings"]) { throw "Required proxy configuration is missing." }
    $proxy = $network.proxy; $settings = $settingsDocument.settings
    if ($proxy.enabled -and $proxy.proxy_type -eq $endpoint.Type -and $proxy.host -eq $endpoint.Host -and $proxy.port -eq $endpoint.Port -and
        $settings.proxyEnabled -and $settings.proxyType -eq $endpoint.Type -and $settings.proxyHost -eq $endpoint.Host -and $settings.proxyPort -eq $endpoint.Port) {
        Write-Output "Proxy is already compatible. No changes."; return
    }
    if (-not $proxy.enabled -or $proxy.proxy_type -ne "system" -or -not $settings.proxyEnabled -or $settings.proxyType -ne "system") {
        throw "An existing manual proxy or disabled proxy is retained; this repair only converts enabled system proxy settings."
    }
    if ($proxy.username -or ($proxy.PSObject.Properties["password"] -and $proxy.password)) {
        throw "System proxy configuration contains credential data; configure its explicit route separately."
    }
    Set-Field $proxy "proxy_type" $endpoint.Type
    Set-Field $proxy "host" $endpoint.Host
    Set-Field $proxy "port" $endpoint.Port
    Set-Field $settings "proxyType" $endpoint.Type
    Set-Field $settings "proxyHost" $endpoint.Host
    Set-Field $settings "proxyPort" $endpoint.Port
    Write-Output "Compatible route: $($endpoint.Type) proxy at $($endpoint.Host):$($endpoint.Port)."
    if (-not $Apply) { Write-Output "PREVIEW ONLY. Add -Apply to update the two proxy configuration files."; return }
    $backup = Join-Path $ProfileRoot ("proxy-repair-" + (Get-Date -Format "yyyyMMdd-HHmmss") + "-" + [Guid]::NewGuid().ToString("N"))
    New-PrivateDirectory $backup
    foreach ($record in $handles) {
        $copy = [IO.File]::Open((Join-Path $backup $record.Name), "CreateNew", "Write", "None")
        try { $record.Handle.CopyTo($copy); $copy.Flush($true) } finally { $copy.Dispose() }
        $json = $documents[$record.Name] | ConvertTo-Json -Depth 64
        [IO.File]::WriteAllText((Join-Path $backup ($record.Name + ".new")), $json, [Text.UTF8Encoding]::new($false))
    }
    foreach ($record in $handles) { $record.Handle.Dispose() }
    Assert-AppStopped
    foreach ($record in $handles) {
        Assert-PlainPath $record.Path
        [IO.File]::Replace((Join-Path $backup ($record.Name + ".new")), $record.Path, (Join-Path $backup ($record.Name + ".replaced")))
        $replaced.Add($record)
    }
    Write-Output "PROXY REPAIR COMPLETE. Session, account and credential files were not changed."
    Write-Output "Original configuration backup: $backup"
} catch {
    $failure = $_
    foreach ($record in $replaced) {
        try {
            $restore = Join-Path $backup ($record.Name + ".restore")
            [IO.File]::Copy((Join-Path $backup $record.Name), $restore)
            [IO.File]::Replace($restore, $record.Path, (Join-Path $backup ($record.Name + ".failed")))
        } catch { Write-Warning "Automatic configuration recovery failed; the original file remains in the backup directory." }
    }
    if ($backup) { Write-Warning "Repair failed; original configuration backup: $backup" }
    throw $failure
} finally { foreach ($record in $handles) { $record.Handle.Dispose() } }
