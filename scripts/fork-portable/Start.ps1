[CmdletBinding()]
param([switch]$PrepareOnly)
$ErrorActionPreference = 'Stop'
try {
  if (-not [Environment]::Is64BitOperatingSystem) { throw 'This package requires 64-bit Windows.' }
  # PowerShell 7 parents can pass their incompatible modules to Windows PowerShell.
  # Always load signature verification from this host's built-in module directory.
  Import-Module (Join-Path $PSHOME 'Modules/Microsoft.PowerShell.Security/Microsoft.PowerShell.Security.psd1') -ErrorAction Stop
  $dependencies = Join-Path $PSScriptRoot 'dependencies'
  foreach ($name in @('vc_redist.x64.exe', 'MicrosoftEdgeWebView2RuntimeInstaller.exe')) {
    $file = Join-Path $dependencies $name
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing $name. Extract the complete portable ZIP again." }
    $signature = Get-AuthenticodeSignature -LiteralPath $file
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '\ACN=Microsoft Corporation(?:,|\z)') {
      throw "The bundled $name does not have a valid Microsoft signature."
    }
  }
  $vcRuntime = Get-ItemProperty -LiteralPath 'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64' -ErrorAction SilentlyContinue
  if ($vcRuntime.Installed -ne 1) {
    Write-Host 'Installing the bundled Microsoft Visual C++ runtime...'
    $installation = Start-Process -FilePath (Join-Path $dependencies 'vc_redist.x64.exe') -ArgumentList '/install', '/passive', '/norestart' -Wait -PassThru
    if ($installation.ExitCode -notin @(0, 1638, 3010)) { throw "Visual C++ installation failed with code $($installation.ExitCode)." }
    if ($installation.ExitCode -eq 3010) { Write-Host 'Windows requested a restart after runtime installation.' }
  }
  $webviewPaths = @(
    'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
    'Registry::HKEY_CURRENT_USER\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
  )
  $webview = Get-ItemProperty -LiteralPath $webviewPaths -ErrorAction SilentlyContinue | Where-Object { $_.pv -and $_.pv -ne '0.0.0.0' }
  if (-not $webview) {
    Write-Host 'Installing the bundled Microsoft Edge WebView2 Runtime...'
    $installation = Start-Process -FilePath (Join-Path $dependencies 'MicrosoftEdgeWebView2RuntimeInstaller.exe') -ArgumentList '/silent', '/install' -Wait -PassThru
    if ($installation.ExitCode -ne 0) { throw "WebView2 installation failed with code $($installation.ExitCode)." }
  }
  Write-Host 'Windows dependencies are ready.'
  if (-not $PrepareOnly) {
    $application = Start-Process -FilePath (Join-Path $PSScriptRoot 'Drive-for-Telegram-Wanqiua.exe') -WorkingDirectory $PSScriptRoot -PassThru
    $application.WaitForExit()
    exit $application.ExitCode
  }
} catch {
  Write-Error $_
  exit 1
}
