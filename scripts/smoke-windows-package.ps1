[CmdletBinding()]
param(
  [string]$BundleDirectory = 'app/src-tauri/target/release/bundle/nsis',
  [switch]$InspectOnly,
  [switch]$OfflineDependencies
)
$ErrorActionPreference = 'Stop'
$installers = @(Get-ChildItem -Path $BundleDirectory -Filter '*-setup.exe' -File)
if ($installers.Count -eq 0) { throw 'No packaged NSIS installer found.' }
$sevenZip = Join-Path $env:ProgramFiles '7-Zip/7z.exe'
$webviewInstaller = if ($OfflineDependencies) { 'MicrosoftEdgeWebView2RuntimeInstaller.exe' } else { 'MicrosoftEdgeWebview2Setup.exe' }
foreach ($installer in $installers) {
  $inspectionRoot = Join-Path $env:TEMP ('telegram-drive-dependency-smoke-' + [guid]::NewGuid().ToString('N'))
  try {
    New-Item -ItemType Directory -Path $inspectionRoot | Out-Null
    $filters = @('-ir!vc_redist.x64.exe', "-ir!$webviewInstaller")
    if ($OfflineDependencies) { $filters = @() }
    & $sevenZip x -y "-o$inspectionRoot" @filters -- $installer.FullName | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Could not extract the packaged Windows dependencies.' }
    foreach ($name in @('vc_redist.x64.exe', $webviewInstaller)) {
      $files = @(Get-ChildItem -LiteralPath $inspectionRoot -Filter $name -Recurse -File)
      if ($files.Count -ne 1) { throw "Expected one bundled $name, found $($files.Count)." }
      $signature = Get-AuthenticodeSignature -LiteralPath $files[0].FullName
      if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '\ACN=Microsoft Corporation(?:,|\z)') {
        throw "The packaged $name lacks a valid Microsoft signature."
      }
    }
    if ($OfflineDependencies) {
      & node (Join-Path $PSScriptRoot 'verify-fork-package.cjs') (Join-Path $inspectionRoot 'app.exe') installer
      if ($LASTEXITCODE -ne 0) { throw 'Windows installer content verification failed.' }
    }
    Write-Host "Verified embedded Microsoft runtime installers in $($installer.Name)."
  } finally {
    if (Test-Path -LiteralPath $inspectionRoot) { Remove-Item -LiteralPath $inspectionRoot -Recurse -Force }
  }
}
if ($InspectOnly) { return }
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Run installer smoke only in a disposable Windows CI user/VM.' }
foreach ($installer in $installers) {
  $installRoot = Join-Path $env:TEMP ('telegram-drive-installer-smoke-' + [guid]::NewGuid().ToString('N'))
  $startupFailure = $null
  try {
    # NSIS requires /D last and without surrounding quotes. This generated TEMP
    # path is not accepted from untrusted caller input.
    $installation = Start-Process -FilePath $installer.FullName -ArgumentList @('/S', "/D=$installRoot") -PassThru
    if (-not $installation.WaitForExit(120000)) { Stop-Process -Id $installation.Id -Force; throw 'Installer smoke timed out.' }
    if ($installation.ExitCode -ne 0) { throw "Installer failed: $($installation.ExitCode)" }
    $applications = @(Get-ChildItem -Path $installRoot -Filter '*.exe' -File | Where-Object { $_.Name -notmatch 'uninstall|vc_redist|^(ffmpeg|ffprobe)\.exe$' })
    if ($applications.Count -ne 1) { throw "Expected one installed application, found $($applications.Count)" }
    if ($env:WINDOWS_SIGNING_PROVIDER -eq 'signpath') {
      $signedDir = Join-Path $env:RUNNER_TEMP 'signpath-signed-app'
      foreach ($name in @('app.exe', 'uninstall.exe')) {
        $installed = Join-Path $installRoot $name
        $expected = Join-Path $signedDir $name
        if ((Get-FileHash -LiteralPath $installed).Hash -ne (Get-FileHash -LiteralPath $expected).Hash) {
          throw "Installed $name differs from the verified SignPath payload."
        }
      }
    }
    $token = & node -e 'process.stdout.write("0" + require("node:crypto").randomBytes(16).toString("hex").slice(1))'
    if ($LASTEXITCODE -ne 0) { throw 'Could not generate private smoke nonce.' }
    & node (Join-Path $PSScriptRoot 'packaged-startup-smoke.cjs') --disposable-user --executable $applications[0].FullName --run-token $token --expected-bundle-type nsis
    if ($LASTEXITCODE -ne 0) { throw 'Packaged Windows startup readiness failed.' }
  } catch { $startupFailure = $_; throw }
  finally {
    try { if (Test-Path $installRoot) { Remove-Item -Recurse -Force $installRoot } }
    catch { if ($null -eq $startupFailure) { throw }; Write-Warning "Installer cleanup also failed: $_" }
  }
}
# Registry/shortcuts/keyring effects are confined to the disposable CI VM, not
# considered isolated by /D or environment-variable overrides alone.
