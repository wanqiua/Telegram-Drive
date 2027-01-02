[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidatePattern('^r[1-9][0-9]*$')][string]$Revision = 'r9',
    [string]$MediaTools,
    [ValidatePattern('^[0-9a-f]{7,40}$')][string]$SourceCommit
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path -Parent $PSScriptRoot
$destination = [IO.Path]::GetFullPath($OutputDirectory)
$sourceLabel = $SourceCommit
if (Test-Path -LiteralPath (Join-Path $root '.git')) {
    $sourceLabel = git -C $root rev-parse --short=12 HEAD
    if (git -C $root status --porcelain --untracked-files=normal) {
        if ($env:GITHUB_ACTIONS -eq 'true') { throw 'Release builds require a clean source checkout.' }
        $sourceLabel += '-local'
    }
} elseif (!$SourceCommit) {
    throw 'Provide -SourceCommit from the corresponding release when building from an archive.'
}
if (Test-Path -LiteralPath $destination) { throw 'Choose a new output directory for this build.' }
$output = $destination + '.building-' + [guid]::NewGuid().ToString('N')
New-Item -ItemType Directory -Path $output | Out-Null
$app = Join-Path $root 'app'
$tauriRoot = Join-Path $app 'src-tauri'
& (Join-Path $app 'scripts/prepare-windows-runtime.ps1')
$release = Join-Path $tauriRoot 'target/x86_64-pc-windows-msvc/release'
$version = (Get-Content -Raw (Join-Path $app 'package.json') | ConvertFrom-Json).version
$prefix = "Telegram-Drive_${version}-${Revision}_Windows-x64"
& (Join-Path $PSScriptRoot 'prepare-fork-media.ps1') -MediaTools $MediaTools
$media = Join-Path $tauriRoot 'target/fork-windows/media'
$notices = Join-Path $tauriRoot 'target/fork-windows/THIRD_PARTY_NOTICES.txt'
New-Item -ItemType Directory -Force (Split-Path -Parent $notices) | Out-Null
node (Join-Path $PSScriptRoot 'collect-fork-windows-notices.cjs') $notices
$baseConfig = 'src-tauri/tauri.windows.fork.conf.json'
$credentialServices = @{
    TELEGRAM_API = 'telegram-api'
    PROXY = 'proxy'
}
$variables = @{
    VITE_WINDOWS_FORK = '1'
    TELEGRAM_DRIVE_MOBILE = '0'
    VITE_FORK_REVISION = $Revision
    VITE_FORK_COMMIT = $sourceLabel
    CARGO_TARGET_DIR = Join-Path $tauriRoot 'target'
}
foreach ($service in $credentialServices.GetEnumerator()) {
    $variables["TELEGRAM_DRIVE_FORK_$($service.Key)_KEYRING"] = "io.github.wanqiua.telegramdrive.$($service.Value)"
}
$previous = @{}

Push-Location $app
try {
    foreach ($variable in $variables.GetEnumerator()) {
        $previous[$variable.Key] = [Environment]::GetEnvironmentVariable($variable.Key)
        [Environment]::SetEnvironmentVariable($variable.Key, $variable.Value)
    }
    node ../scripts/check-test-policy.cjs
    node ../scripts/check-ipc-contract.cjs | Out-Null
    npm run i18n:check
    npm run test:e2e -- --project=production-journeys tests/e2e/windows-feature-parity.spec.ts tests/e2e/upload-mode-preference.spec.ts
    $cli = 'node_modules/@tauri-apps/cli/tauri.js'
    $buildArgs = @('build', '--ci', '--no-sign', '--target', 'x86_64-pc-windows-msvc', '--config', $baseConfig)
    node $cli @buildArgs -- --locked
    $installer = Join-Path $release "bundle/nsis/Drive for Telegram - Wanqiua_${version}_x64-setup.exe"
    Copy-Item -LiteralPath $installer -Destination (Join-Path $output "$prefix-setup.exe")
    $sevenZip = Join-Path $env:ProgramFiles '7-Zip/7z.exe'
    $listing = (& $sevenZip l $installer) -join [Environment]::NewLine
    foreach ($entry in @('app.exe', 'LICENSE', 'FORK_NOTICE', 'THIRD_PARTY_NOTICES.txt')) {
        if ($listing -notmatch [regex]::Escape($entry)) { throw "NSIS archive is missing $entry." }
    }
    & (Join-Path $PSScriptRoot 'smoke-windows-package.ps1') -BundleDirectory $output -InspectOnly -OfflineDependencies

    foreach ($service in $credentialServices.GetEnumerator()) {
        Set-Item "Env:TELEGRAM_DRIVE_FORK_$($service.Key)_KEYRING" "io.github.wanqiua.telegramdrive.portable.$($service.Value)"
    }
    node $cli @buildArgs --config src-tauri/tauri.windows.fork.portable.conf.json --no-bundle -- --locked

    $portable = Join-Path $tauriRoot ('target/fork-windows/portable-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $portable | Out-Null
    Copy-Item -LiteralPath (Join-Path $release 'app.exe') -Destination (Join-Path $portable 'Drive-for-Telegram-Wanqiua.exe')
    foreach ($file in @('LICENSE', 'FORK_NOTICE', 'Docs/FORK_WINDOWS_RELEASE.md')) {
        Copy-Item -LiteralPath (Join-Path $root $file) -Destination $portable
    }
    Copy-Item -LiteralPath $notices -Destination $portable
    Copy-Item -Path (Join-Path $media '*') -Destination $portable
    Copy-Item -Path (Join-Path $PSScriptRoot 'fork-portable/Start.*') -Destination $portable
    $dependencies = Join-Path $portable 'dependencies'
    New-Item -ItemType Directory -Path $dependencies | Out-Null
    Copy-Item -LiteralPath (Join-Path $tauriRoot 'resources/vc_redist.x64.exe') -Destination $dependencies
    & $sevenZip e -y "-o$dependencies" '-ir!MicrosoftEdgeWebView2RuntimeInstaller.exe' -- $installer | Out-Host
    & $sevenZip a -tzip -mx=3 (Join-Path $output "$prefix-portable.zip") (Join-Path $portable '*') | Out-Host
    & (Join-Path $PSScriptRoot 'smoke-fork-portable.ps1') -Archive (Join-Path $output "$prefix-portable.zip") -InspectOnly
    Get-ChildItem -LiteralPath $output -File | Sort-Object Name | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName).Hash.ToLowerInvariant(), $_.Name
    } | Set-Content (Join-Path $output 'SHA256SUMS.txt') -Encoding ascii
    [IO.Directory]::Move($output, $destination)
    Write-Host "Built and verified Windows $version-$Revision ($sourceLabel)."
} finally {
    foreach ($variable in $previous.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($variable.Key, $variable.Value)
    }
    Pop-Location
}
