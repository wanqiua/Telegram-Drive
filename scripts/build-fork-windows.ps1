[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDirectory)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path -Parent $PSScriptRoot
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Choose a new output directory for this build.' }
New-Item -ItemType Directory -Path $output | Out-Null
$app = Join-Path $root 'app'
$tauriRoot = Join-Path $app 'src-tauri'
& (Join-Path $app 'scripts/prepare-windows-runtime.ps1')
$release = Join-Path $tauriRoot 'target/x86_64-pc-windows-msvc/release'
$version = (Get-Content -Raw (Join-Path $app 'package.json') | ConvertFrom-Json).version
$prefix = "Drive-for-Telegram-Wanqiua_${version}_x64"
$notices = Join-Path $tauriRoot 'target/fork-windows/THIRD_PARTY_NOTICES.txt'
New-Item -ItemType Directory -Force (Split-Path -Parent $notices) | Out-Null
node (Join-Path $PSScriptRoot 'collect-fork-windows-notices.cjs') $notices
$baseConfig = 'src-tauri/tauri.windows.fork.conf.json'
$credentialServices = @{
    TELEGRAM_API = 'telegram-api'
    PROXY = 'proxy'
    SUPPORTER = 'supporter'
}
$variables = @{
    VITE_WINDOWS_FORK = '1'
    TELEGRAM_DRIVE_SUPPORTER_SERVICE_URL = $null
    TELEGRAM_DRIVE_SUPPORTER_PUBLIC_KEY = $null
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
    npm run i18n:validate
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
    & (Join-Path $PSScriptRoot 'smoke-windows-package.ps1') -BundleDirectory $output -InspectOnly

    foreach ($service in $credentialServices.GetEnumerator()) {
        Set-Item "Env:TELEGRAM_DRIVE_FORK_$($service.Key)_KEYRING" "io.github.wanqiua.telegramdrive.portable.$($service.Value)"
    }
    node $cli @buildArgs --config src-tauri/tauri.windows.fork.portable.conf.json --no-bundle -- --locked

    $portable = Join-Path $output 'portable-staging'
    New-Item -ItemType Directory -Path $portable | Out-Null
    Copy-Item -LiteralPath (Join-Path $release 'app.exe') -Destination (Join-Path $portable 'Drive-for-Telegram-Wanqiua.exe')
    foreach ($file in @('LICENSE', 'FORK_NOTICE', 'Docs/FORK_WINDOWS_RELEASE.md')) {
        Copy-Item -LiteralPath (Join-Path $root $file) -Destination $portable
    }
    Copy-Item -LiteralPath $notices -Destination $portable
    Compress-Archive -Path (Join-Path $portable '*') -DestinationPath (Join-Path $output "$prefix-portable.zip")
} finally {
    foreach ($variable in $previous.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($variable.Key, $variable.Value)
    }
    Pop-Location
}
