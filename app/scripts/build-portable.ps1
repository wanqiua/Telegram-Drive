param(
  [Parameter(Mandatory = $true)][string]$TauriRoot,
  [Parameter(Mandatory = $true)][string]$MediaTools,
  [string]$Name = "Telegram Drive 4.6.0 Windows x64 Portable FFmpeg",
  [string]$SevenZip = "C:\Program Files\7-Zip\7z.exe"
)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path -LiteralPath $TauriRoot).Path
$media = (Resolve-Path -LiteralPath $MediaTools).Path
if ([IO.Path]::GetFileName($Name) -ne $Name) { throw "Invalid portable package name" }
$output = Join-Path $root "target/release/portable"
$directory = Join-Path $output $Name
$archive = Join-Path $output ($Name + ".zip")
if (Test-Path -LiteralPath $archive) { throw "Portable archive already exists; choose a new name" }
$dependencies = Join-Path $directory "Dependencies"
New-Item -ItemType Directory -Force -Path $dependencies | Out-Null
Copy-Item -LiteralPath (Join-Path $root "target/release/app.exe") -Destination (Join-Path $directory "Telegram Drive.exe")
$ffmpeg = Join-Path $media "ffmpeg.exe"
$ffprobe = Join-Path $media "ffprobe.exe"
foreach ($file in @($ffmpeg, $ffprobe)) {
  if (!(Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing FFmpeg executable: $file" }
  Copy-Item -LiteralPath $file -Destination $directory
}
# The Windows shared build keeps FFmpeg's runtime beside the executables.
# Copy every DLL so the portable directory works without a machine-wide FFmpeg install.
$dlls = @(Get-ChildItem -LiteralPath $media -Filter "*.dll" -File)
if ($dlls.Count -eq 0) { throw "Missing FFmpeg runtime DLLs in $media" }
foreach ($dll in $dlls) { Copy-Item -LiteralPath $dll.FullName -Destination $directory }
$mediaParent = Split-Path -Parent $media
$licenseSource = @((Join-Path $media "FFmpeg-LICENSE.txt"), (Join-Path $media "LICENSE"), (Join-Path $mediaParent "LICENSE")) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
$readmeSource = @((Join-Path $media "FFmpeg-README.txt"), (Join-Path $media "README.txt"), (Join-Path $mediaParent "README.txt")) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if (!$licenseSource -or !$readmeSource) { throw "Missing FFmpeg license or README in $media" }
Copy-Item -LiteralPath $licenseSource -Destination (Join-Path $directory "FFmpeg-LICENSE.txt")
Copy-Item -LiteralPath $readmeSource -Destination (Join-Path $directory "FFmpeg-README.txt")
Copy-Item -LiteralPath (Join-Path $root "resources/vc_redist.x64.exe") -Destination (Join-Path $dependencies "vc_redist.x64.exe")
$readme = @(
  "Telegram Drive 4.6.0 — Windows x64 免安装版",
  "",
  "先完全退出旧版本（包括系统托盘），解压后运行 Telegram Drive.exe。",
  "账号和设置仍使用本机应用数据目录，已有配置保留；并非将账号数据存储在便携目录。",
  "若缺少 Visual C++ 运行库，请安装 Dependencies\vc_redist.x64.exe。",
  "需要系统已安装 Microsoft Edge WebView2 Runtime。",
  "",
  "内置 FFmpeg 与 FFprobe，可用于视频切分、播放和无损合并下载。",
  "播放器提供统一时间轴、分段自动接续、提前缓冲，以及支持格式的统一 HLS 播放入口。",
  "大文件上传按段生成、上传并释放临时文件；失败或取消时保留恢复凭证，重试接续未完成内容。",
  "设置 → 常规 → 存储 → 上传分片存储，可选择临时目录、缓存上限和保留可用空间。",
  "上传分片临时文件提供独立清理入口；原文件缺失、归属不明或仍在使用的数据会保留。",
  "旧视频完整分段会在文件夹、缓存和资料库中聚合显示；缺段或重复时保留独立文件。",
  "右键可编辑标签、检查视频分段，以及零重传合并 Telegram 媒体组。",
  "合并默认保留原始消息；Telegram 每组最多 10 个分段，原有文件格式不变。",
  "主页提供标签、未标记、多标签与跨文件夹筛选；常用标签可直接管理。",
  "",
  "第三方许可请参阅 FFmpeg-LICENSE.txt 和 FFmpeg-README.txt。",
  "自动化 Telegram 回归使用受控响应，真实账号的发送与播放仍需实机验收。"
) -join [Environment]::NewLine
[IO.File]::WriteAllText((Join-Path $directory "README.txt"), $readme, [Text.UTF8Encoding]::new($false))
if ((Get-FileHash -LiteralPath (Join-Path $directory "Telegram Drive.exe")).Hash -ne (Get-FileHash -LiteralPath (Join-Path $root "target/release/app.exe")).Hash) { throw "Portable executable verification failed" }
& $SevenZip a -tzip -mx=5 $archive $directory
if ($LASTEXITCODE -ne 0) { throw "Portable compression failed" }
& $SevenZip t $archive
if ($LASTEXITCODE -ne 0) { throw "Portable integrity check failed" }
$digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
$checksum = $archive + ".sha256"
[IO.File]::WriteAllText($checksum, ($digest + "  " + [IO.Path]::GetFileName($archive) + [Environment]::NewLine), [Text.UTF8Encoding]::new($false))
Get-Item -LiteralPath $archive, $checksum | Select-Object FullName, Length
