# Embedded in the Windows executable. Arguments are process environment values, never script text.
$ErrorActionPreference = 'Stop'
$application = $env:DRIVE_APP
$base = [IO.Path]::GetDirectoryName($application)
$package = $env:DRIVE_PACKAGE
$parentProcess = [Diagnostics.Process]::GetProcessById([int]$env:DRIVE_PARENT)
$portable = $package.EndsWith('-portable.zip')
$approved = $false
$keepBackup = $false
$replaced = @()
$files = @('LICENSE', 'FORK_NOTICE', 'THIRD_PARTY_NOTICES.txt', 'FORK_WINDOWS_RELEASE.md',
           'Start.cmd', 'Start.ps1', 'Drive-for-Telegram-Wanqiua.exe')
try {
  # Keep the verified file locked through extraction or installer launch.
  $stream = [IO.File]::OpenRead($package)
  $hash = [Security.Cryptography.SHA256]::Create()
  $digest = [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '')
  if ($digest -ne $env:DRIVE_DIGEST) { throw 'Package verification failed.' }
  $env:DRIVE_APP = $env:DRIVE_PACKAGE = $env:DRIVE_PARENT = $env:DRIVE_DIGEST = $null
  if ($portable) {
    if ([IO.Path]::GetFileName($application) -ine $files[-1]) { throw 'Unexpected portable executable name.' }
    Add-Type -AssemblyName System.IO.Compression
    $stream.Position = 0
    $archive = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Read)
    if ($archive.Entries.Count -ne $files.Count) { throw 'Unexpected portable ZIP contents.' }
    $stage = Join-Path $base ('.drive-update-' + [guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($stage) | Out-Null
    foreach ($name in $files) {
      $entry = $archive.GetEntry($name)
      if (!$entry -or $entry.Length -le 0 -or $entry.Length -gt 192MB) { throw 'Invalid portable ZIP entry.' }
      $target = Join-Path $base $name
      if ([IO.File]::Exists($target) -and ([IO.File]::GetAttributes($target) -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Refusing to replace a linked portable file.'
      }
      $inputStream = $entry.Open()
      $outputStream = [IO.File]::Open((Join-Path $stage $name), [IO.FileMode]::CreateNew)
      try { $inputStream.CopyTo($outputStream) }
      finally { $outputStream.Dispose(); $inputStream.Dispose() }
    }
    $archive.Dispose()
  } elseif (!$package.EndsWith('-setup.exe')) { throw 'Unexpected installer name.' }

  [Console]::WriteLine('READY')
  if ([Console]::ReadLine() -cne 'INSTALL') { throw 'Update cancelled.' }
  $approved = $true
  if (!$parentProcess.WaitForExit(120000)) { throw 'The application did not exit.' }
  if ($portable) {
    try {
      # Only replace release-owned files. The existing portable profile stays in place.
      foreach ($name in $files) {
        $target = Join-Path $base $name
        $source = Join-Path $stage $name
        if ([IO.File]::Exists($target)) { [IO.File]::Replace($source, $target, ($source + '.old')) }
        else { [IO.File]::Move($source, $target) }
        $replaced += $name
      }
      Start-Process -FilePath $application -WorkingDirectory $base
    } catch {
      $keepBackup = $true
      foreach ($name in $replaced) {
        $backup = Join-Path $stage ($name + '.old')
        $target = Join-Path $base $name
        if ([IO.File]::Exists($backup)) { [IO.File]::Replace($backup, $target, (Join-Path $stage $name)) }
        else { [IO.File]::Delete($target) }
      }
      $keepBackup = $false
      throw
    }
  } else {
    $installer = Start-Process -FilePath $package -ArgumentList '/P', '/UPDATE', '/R' -PassThru
    $installer.WaitForExit()
    if ($installer.ExitCode -ne 0) { throw 'Windows setup failed.' }
  }
} catch {
  if ($approved) {
    Add-Type -AssemblyName System.Windows.Forms
    [Windows.Forms.MessageBox]::Show('Update failed. Please retry using the Windows release on GitHub.', 'Drive for Telegram') | Out-Null
  }
  throw
} finally {
  if ($archive) { $archive.Dispose() }
  if ($stream) { $stream.Dispose() }
  if ($hash) { $hash.Dispose() }
  if ($stage -and !$keepBackup) {
    foreach ($name in $files) {
      [IO.File]::Delete((Join-Path $stage $name))
      [IO.File]::Delete((Join-Path $stage ($name + '.old')))
    }
    [IO.Directory]::Delete($stage)
  }
  [IO.File]::Delete($package)
  [IO.Directory]::Delete([IO.Path]::GetDirectoryName($package))
}
