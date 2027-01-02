[CmdletBinding()]
param(
  [Parameter(Mandatory)][string]$Archive,
  [switch]$InspectOnly
)
$ErrorActionPreference = 'Stop'
$destination = Join-Path $env:TEMP ('telegram-drive-portable-smoke-' + [guid]::NewGuid().ToString('N'))
try {
  Expand-Archive -LiteralPath $Archive -DestinationPath $destination
  foreach ($name in @('Start.cmd', 'Start.ps1', 'Drive-for-Telegram-Wanqiua.exe', 'dependencies/vc_redist.x64.exe', 'dependencies/MicrosoftEdgeWebView2RuntimeInstaller.exe')) {
    if (-not (Test-Path -LiteralPath (Join-Path $destination $name) -PathType Leaf)) {
      throw "Portable archive is missing $name."
    }
  }
  foreach ($name in @('vc_redist.x64.exe', 'MicrosoftEdgeWebView2RuntimeInstaller.exe')) {
    $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $destination "dependencies/$name")
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '\ACN=Microsoft Corporation(?:,|\z)') {
      throw "The portable $name lacks a valid Microsoft signature."
    }
  }
  & node (Join-Path $PSScriptRoot 'verify-fork-package.cjs') (Join-Path $destination 'Drive-for-Telegram-Wanqiua.exe') portable
  if ($LASTEXITCODE -ne 0) { throw 'Windows portable content verification failed.' }
  if ($InspectOnly) { return }
  if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Run dependency preparation only in a disposable Windows CI user/VM.' }
  $launcher = Join-Path $destination 'Start.ps1'
  # Exercise the shipped dependency preparation twice to cover subsequent launches.
  1..2 | ForEach-Object {
    & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $launcher -PrepareOnly
    if ($LASTEXITCODE -ne 0) { throw 'Portable dependency preparation failed.' }
  }
  & node (Join-Path $PSScriptRoot 'packaged-startup-smoke.cjs') --executable (Join-Path $destination 'Drive-for-Telegram-Wanqiua.exe') --portable-profile --portable-launcher
  if ($LASTEXITCODE -ne 0) { throw 'Prepared portable application startup failed.' }
} finally {
  if (Test-Path -LiteralPath $destination) { Remove-Item -LiteralPath $destination -Recurse -Force }
}
