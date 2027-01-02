# 外部播放器 A、B 第二轮修复

本轮保留直连、普通播放列表、显式 HLS 和显式虚拟 MP4 的结构。虚拟 MP4 仍须显式选择，自动最佳方式没有启用。没有提交、推送或发布 Android 工程。

| 审查项 | 根因与修改文件 | E2E 回归 |
| --- | --- | --- |
| P1-01 虚拟索引票据 | `media_virtual.rs` 成功路径解除 RAII，留下没有所有者的票据。现在正常结束、失败、取消和超时均由 BuildTicket 释放。 | 30 次冷构建，穿插播放列表和 PotPlayer 直连；成功构建后的来源票据为 0。 |
| P1-01 播放列表票据 | `media_external/direct.rs` 原来只撤销列表自身。现在列表拥有来源票据，撤销和析构均释放；`media_external.rs` 在账号更换后主动关闭保留交接；`media_access.rs` 按清理范围撤销来源。上限仍为 8。 | 30 次交接，逐条验证旧列表和全部旧分片 URL 失效；清理相关文件缓存后也失效。 |
| P1-02 Range 重查全部分片 | `commands/video_metadata.rs` 复用 MediaResolutionCache 的短期来源快照及已验证客户端，账号和连接代际变化时重新验证，缓存命中不再调用 get_me；加密策略重新检查。`media_virtual.rs` 只解析实际 Range 涉及的分片及被通知失效的身份。 | HEAD、索引读取、尾部 Range 的解析计数；缓存过期或连接代际变化后，尾部 Range 只新增一次解析；正式账号生命周期通知释放旧客户端缓存。 |
| P1-02 临时故障关闭会话 | 临时解析失败返回 503 并保留会话；供流读取失败使相关来源过期，下一次请求按需重新解析；明确消失、身份和加密策略变化仍拒绝来源。`file_inventory.rs` 将变更接入来源失效，`server.rs` 防止失效中的旧解析重新发布。 | 解析故障和真实文件读取失败后的同 URL 重试；既有文件替换和账号切换回归。 |
| P1-03 动态时长未交接 | `localPlayer.ts`、`useLocalPlayerHandoff.ts`、`LocalPlayerButton.tsx`、`UnifiedPlayerMenus.tsx` 传递探测时长、分片序号和段内位置。`media_external.rs` 验证输入；`direct.rs` 无提示时只探测定位所需的 MP4 元数据。 | 浏览器真实解码补齐时长后跨片交接；Native 无时长续播、显式段内定位、无时长从头起播及非法分片提示。 |
| P1-04 清理范围过大 | `media_virtual.rs` 去掉全局 CACHE_EPOCH，按账号、文件及构建槽取消。清理和发布共用锁；已清理索引不能再打开会话。 | 清理文件 999 时构建继续；两部影片并发构建时只取消被清理的一部；共享等待者取消、超时和全部清理。 |
| P2-01 累计预算 | MetaSource 使用整个构建共享的 96 MiB 剩余预算，在请求和分配前检查；逐片解析并释放原始 moov，在展开样本前检查累计样本上限。每片 32 MiB moov 限制保留。 | 四片各约 25 MiB moov 的累计预算拒绝，不发布 URL。 |
| P2-02 loopback 地址 | `bootstrap/services.rs` 保存实际 SocketAddr；直连、列表、HLS 来源、索引构建及虚拟 URL 使用统一基地址。`server.rs` 在绑定和启动时发布实际地址。 | 实际 IPv4、IPv6 listener 和被占用首选端口的回退；逐条 HTTP 读取列表来源。 |
| P2-03 在线交接暂停 | onOpened 传递交接方式；在线交接保持播放状态，下载后打开成功才暂停。 | 浏览器在线交接前后持续播放及用户手动暂停；既有下载、取消和启动失败回归。 |
| P2-04 混合 stss | 任一分片存在 stss 时，为所有分片合并显式或隐式同步样本；全部缺省时继续省略 stss。 | 真实全帧内视频，显式/隐式 stss 两种顺序，在线 HTTP 的 FFprobe 同步标记及 FFmpeg 跨片 seek。 |
| 普通构建警告 | disk_stream 只在使用该磁盘来源的 Native E2E 配置下编译。 | 普通 Rust 构建、格式及 Clippy。 |
| 在线 HTTP 解码 | 新用例将真实虚拟 URL 直接交给 FFmpeg，不先下载成本地虚拟文件。 | 起播、跨片 seek 帧校验和两条 AAC 音轨的 PCM 字节对比。 |

来源快照最长复用 120 秒；本地已知的库存变更立即使相关来源失效，账号代际始终重新检查。没有收到本地通知的远端替换，在下一次相关来源的过期解析时检测。这与现有媒体解析缓存的短期快照边界一致，不代表实时监视 Telegram。

## 验证结果

- 定向浏览器 E2E：20/20 通过，使用当前生产构建和 Chromium 的真实媒体解码。
- Native 定向：虚拟 MP4 **19/19**，播放列表/直连 **11/11** 通过；合计 **30/30**。两套均独立重跑，另有完整套件中的覆盖。
- 完整 Native：**459 通过、4 失败、0 跳过**，共 463 项。四项失败列在下表，不能记作整套通过。
- 完整浏览器：**366 通过、1 失败**，共 367 项。生产项目 313 项通过；开发夹具的上传保护重载用例未通过。该用例单独重跑通过，开发项目重跑仍失败；尝试延长等待没有解决问题，已恢复原来的超时和全部断言。
- 本地化目录用例原来直接在主页找频道说明。现在先打开创建文件夹对话框，并显式启用原有说明设置，保留原断言和 24 语言检查；定向及后续全量执行中的该用例通过。
- 前端类型检查、生产构建、包体预算、安全配置、IPC、本地化和测试策略检查通过。
- 普通 Rust 构建、Clippy（含 Native E2E、全部目标、`-D warnings`）和 Rust 格式检查通过；disk_stream 和新增的仅测试使用的 AtomicU64 未使用警告均已消除。构建脚本仍输出原有的 native locale subset 信息。
- npm 审计：镜像未实现审计接口；使用官方 registry 重试通过，匹配已有临时基线。
- Rust 依赖审计未运行：本机未安装 cargo-audit；现有依赖基线时效检查通过。

| 全量未通过用例 | 实际结果与复核 |
| --- | --- |
| `release_partial_catalog_serves_rest_and_dav_without_pruning_known_older_files` | 50,000 项 DAV 响应读取在 60 秒超时；单独重跑仍复现。位置：`app/src-tauri/tests/native_e2e.rs:8562`。 |
| `retry_failed_uploads_preserves_other_states_account_scope_and_durable_inputs` | 全量执行失败；单独重跑通过。没有据此把全量失败改为通过。位置：`app/src-tauri/tests/native_e2e.rs:12689`。 |
| `split_upload_recovery_preserves_confirmed_albums_when_later_document_references_expire` | 分片恢复的字节数量断言不一致：543176 与 676949；单独重跑仍复现。位置：`app/src-tauri/tests/native_e2e/split_naming.rs:936`。 |
| `split_upload_recovery_rejects_damaged_receipt_shapes_without_uploading_or_publishing` | short_names 场景返回 MEDIA_SPLIT_PLAN_INVALID，与用例期望不符；单独重跑仍复现。位置：`app/src-tauri/tests/native_e2e/split_naming.rs:667`。 |
| 开发夹具上传保护弹窗重载 | 分别在重新加载后的 Upload、原生列表计数或按需加载弹窗处超时；单独重跑通过，完整和开发项目重跑仍未通过。保留全部原始保护、队列和新选择断言，没有跳过。位置：`app/tests/e2e/upload-protection.spec.ts:22`。 |

以上额外失败没有在本轮扩大修改库存、传输重试和上传分片恢复流程。全量门禁仍未通过；本轮 A/B 修复的定向通过结果不能替代全量通过。

Native 的 Telegram 消息与下载来源、外部播放器可执行文件是受控边界；HTTP、存储、MP4 素材、FFmpeg/FFprobe 和子进程为真实执行。原始三分片影片、真实 Telegram 网络、已安装 PotPlayer 的画面/声音、长时间播放及跨平台设备验收仍需实际执行，不能由 fixture 结果替代。
