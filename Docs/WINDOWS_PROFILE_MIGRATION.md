# Windows 安装版账号迁移

`Drive for Telegram - Wanqiua` 使用应用标识 `io.github.wanqiua.telegramdrive`，旧版使用 `com.cameronamer.telegramdrive`。Windows 将它们的应用数据和凭据视为不同的应用，因此首次启动安装版可能要求重新登录。

迁移脚本是 `scripts/migrate-windows-profile.ps1`，适用于 Windows PowerShell 5.1 和 PowerShell 7。使用原来登录旧版的 Windows 用户运行，无需以管理员身份运行。脚本不启动应用，不连接 Telegram，不上传数据。

## 使用

1. 完全退出旧版和安装版，包括系统托盘中的程序；迁移过程中保持关闭。
2. 在仓库根目录打开 PowerShell，先预览：

   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\migrate-windows-profile.ps1
   ```

3. 预览成功后执行：

   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\migrate-windows-profile.ps1 -Apply
   ```

4. 看到 `MIGRATION COMPLETE` 后打开安装版。Telegram 仍会验证会话是否有效；已被撤销或过期的会话无法通过复制恢复。

默认迁移目录：

如果账号已经显示但仍停留在登录页，旧版的 `system` 代理设置可能不被这份安装版支持。`scripts/repair-windows-migrated-proxy.ps1` 会读取当前 Windows 静态系统代理，将两个应用代理配置转换为安装版支持的 HTTP/HTTPS/SOCKS5 地址；它不更改会话、账号索引或凭据。先退出安装版，再执行：

```powershell
# 默认预览
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\repair-windows-migrated-proxy.ps1
# 执行修复，并备份原来的两份配置
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\repair-windows-migrated-proxy.ps1 -Apply
```

看到 `PROXY REPAIR COMPLETE` 后重新打开安装版。备份位于安装版数据目录中的 `proxy-repair-日期-随机标识` 文件夹。脚本只转换启用的系统代理配置，保留已设置的手动代理；相同修复重复执行不会产生新备份。静态系统代理变化后需要更新安装版的手动代理地址。PAC/WPAD 或没有启用静态代理时，需要明确提供端点，例如 `-SystemProxyAddress 127.0.0.1:10809`，不要猜测端口，也不要在参数中包含密码。

迁移目录如下：

| 用途 | 路径 |
| --- | --- |
| 旧版来源 | `%APPDATA%\com.cameronamer.telegramdrive` |
| 安装版目标 | `%APPDATA%\io.github.wanqiua.telegramdrive` |
| 备份与报告 | `%APPDATA%\telegram-drive-migration-日期-随机标识` |

若下载的是单独的脚本，将命令中的路径换成下载文件的实际路径即可。`-DataParent`、`-SourceIdentifier`、`-DestinationIdentifier` 可指定同一父目录下的其他应用标识，主要用于受控测试和其他本机分发版本。

## 迁移内容与保护

脚本复制完整的旧版 Roaming 数据目录，包括配置、设置、多账号索引、账号会话及 SQLite WAL/SHM 文件、传输记录、分享数据、加密密钥库和离线文件。它通过 Windows Credential Manager 复制主账号与副账号的 API Hash，以及代理密码，使用与 Rust keyring 相同的凭据名称。凭据值不写入报告或控制台；已有文件中的历史配置按原样保留。

Local 目录中的 WebView 浏览器缓存不会迁移，安装版会重新创建自己的浏览器环境。迁移需要足够磁盘空间容纳旧版数据的完整副本；目标旧目录通过同卷移动保留。

默认预览只检查，不改变应用目录或凭据。执行时脚本先拒绝仍在运行的应用、被占用的文件和目录中的 junction/symlink，再持有来源文件的独占读句柄、复制到私有暂存目录并逐文件校验 SHA-256，最后替换目标目录。备份目录仅向当前用户及 SYSTEM 授权，包含私人账号数据，应留在本机。

若安装版已有会话、账号索引、加密密钥库或不同的 Windows 凭据，脚本停止，不覆盖它们。旧目录和旧凭据始终保留。成功迁移后重复运行会保留安装版当前状态，不重新覆盖使用后的设置。没有旧凭据时不会凭空生成凭据；有效会话恢复只需要保存的 API ID，但以后重新登录可能仍需补填 API Hash。

## 失败与恢复

出现可捕获的执行错误时，脚本尝试恢复原目标目录，并删除本次新建的目标凭据。未完成的暂存目录、已复制文件和备份会保留用于检查；恢复失败会明确输出警告。断电、强制终止进程或迁移时另行启动应用不受脚本的异常回滚保证。

需要人工恢复时，先退出两个应用，在脚本输出的备份目录中检查 `previous-profile`。将当前安装版目标目录改名保留，再将 `previous-profile` 移回原来的目标路径。不要直接合并两个账号的数据目录。若希望撤销成功迁移，报告中的 `new_credential_targets` 仅列出本次新建的 Windows 普通凭据名称，可在 Windows 凭据管理器中按名称检查和删除；旧凭据不受影响。

## 回归验证

```powershell
node --test scripts/e2e/windows-profile-migration.e2e.cjs
node scripts/check-test-policy.cjs
```

Windows E2E 通过真实 PowerShell 子进程、文件系统和随机命名的测试专用 Windows 凭据验证预览、复制、冲突拒绝、junction/文件占用拒绝、重复运行、多账号及失败回滚。SQLite 由独立子进程创建并带有已提交的 WAL，迁移后另一个子进程读取其账号记录。非 Windows 平台跳过这些旅程，不能视为通过。真实 Telegram 登录、实际安装版界面和真实用户账号迁移仍需本机验收。
