[CmdletBinding()]
param([string]$MediaTools)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$policy = Get-Content -Raw (Join-Path $root 'dependency-policy/windows-ffmpeg.json') | ConvertFrom-Json -AsHashtable
$staging = Join-Path $root 'app/src-tauri/target/fork-windows'
$media = Join-Path $staging 'media'
New-Item -ItemType Directory -Force -Path $media | Out-Null

# Pin the WinGet Gyan.FFmpeg.Shared x64 archive and the individual files used by both packages.
if (!$MediaTools) {
    $archive = Join-Path $staging 'ffmpeg-9.1-full_build-shared.zip'
    if (!(Test-Path -LiteralPath $archive) -or (Get-FileHash $archive).Hash -ine $policy.sha256) {
        Invoke-WebRequest -Uri $policy.url -OutFile $archive
    }
    if ((Get-FileHash -LiteralPath $archive).Hash -ine $policy.sha256) { throw 'Unexpected FFmpeg archive digest.' }
    Expand-Archive -LiteralPath $archive -DestinationPath $staging -Force
    $MediaTools = Join-Path $staging 'ffmpeg-9.1-full_build-shared/bin'
}
$bin = (Resolve-Path -LiteralPath $MediaTools).Path
foreach ($entry in $policy.files.GetEnumerator()) {
    $name = $entry.Key
    $source = Join-Path $bin $name
    if ($name -in @('FFmpeg-LICENSE.txt', 'FFmpeg-README.txt')) {
        $leaf = if ($name -eq 'FFmpeg-LICENSE.txt') { 'LICENSE' } else { 'README.txt' }
        $source = Join-Path $bin $leaf
        if (!(Test-Path -LiteralPath $source)) { $source = Join-Path (Split-Path -Parent $bin) $leaf }
    }
    if ((Get-FileHash -LiteralPath $source).Hash -ine $entry.Value) { throw "Unexpected FFmpeg file: $name" }
    Copy-Item -LiteralPath $source -Destination (Join-Path $media $name) -Force
}
foreach ($item in Get-ChildItem -LiteralPath $media -Force) {
    if (!$policy.files.Contains($item.Name) -or $item.LinkType -or $item.PSIsContainer) {
        throw "Unexpected Windows media resource: $($item.Name)"
    }
}
Write-Host "Verified $($policy.files.Count) pinned FFmpeg files."
