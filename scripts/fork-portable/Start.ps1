[CmdletBinding()]
param([switch]$PrepareOnly)
$ErrorActionPreference = 'Stop'
if (-not [Environment]::Is64BitOperatingSystem) { throw 'This package requires 64-bit Windows.' }
# Load verification from Windows PowerShell even if the parent uses PowerShell 7.
Import-Module (Join-Path $PSHOME 'Modules/Microsoft.PowerShell.Security/Microsoft.PowerShell.Security.psd1') -ErrorAction Stop

function Confirm-MicrosoftInstaller([string]$Path) {
  $signature = Get-AuthenticodeSignature -LiteralPath $Path
  if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '\ACN=Microsoft Corporation(?:,|\z)') {
    throw "The bundled $([IO.Path]::GetFileName($Path)) does not have a valid Microsoft signature."
  }
}

function Install-Runtime([string]$Name, [string]$Url, [string[]]$Arguments) {
  $file = Join-Path $dependencies $Name
  if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    $file = Join-Path $staging $Name
    Write-Host "Downloading $Name from Microsoft..."
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $file -TimeoutSec 180
  }
  Confirm-MicrosoftInstaller $file
  $installation = Start-Process -FilePath $file -ArgumentList $Arguments -Wait -PassThru
  if ($installation.ExitCode -eq 3010) { Write-Host 'Windows requested a restart after runtime installation.' }
  elseif ($installation.ExitCode -notin @(0, 1638)) { throw "$Name failed with code $($installation.ExitCode)." }
}

$dependencies = Join-Path $PSScriptRoot 'dependencies'
# A previous portable installation may still have offline installers.
foreach ($name in @('vc_redist.x64.exe', 'MicrosoftEdgeWebView2RuntimeInstaller.exe')) {
  $file = Join-Path $dependencies $name
  if (Test-Path -LiteralPath $file -PathType Leaf) { Confirm-MicrosoftInstaller $file }
}
$staging = Join-Path $env:TEMP ('drive-runtimes-' + [guid]::NewGuid().ToString('N'))
try {
  $vcRuntime = Get-ItemProperty -LiteralPath 'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64' -ErrorAction SilentlyContinue
  if ($vcRuntime.Installed -ne 1) {
    Install-Runtime 'vc_redist.x64.exe' 'https://aka.ms/vc14/vc_redist.x64.exe' @('/install', '/passive', '/norestart')
  }
  $webviewPaths = @(
    'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
    'Registry::HKEY_CURRENT_USER\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
  )
  $webview = Get-ItemProperty -LiteralPath $webviewPaths -ErrorAction SilentlyContinue | Where-Object { $_.pv -and $_.pv -ne '0.0.0.0' }
  if (-not $webview) {
    Install-Runtime 'MicrosoftEdgeWebView2RuntimeInstaller.exe' 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' @('/silent', '/install')
  }
  Write-Host 'Windows dependencies are ready.'
} finally {
  if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
}
if (-not $PrepareOnly) {
  $application = Start-Process -FilePath (Join-Path $PSScriptRoot 'Drive-for-Telegram-Wanqiua.exe') -WorkingDirectory $PSScriptRoot -PassThru
  $application.WaitForExit()
  exit $application.ExitCode
}
