# ChatGPT 双通道

包含本功能的 Linger 可在新建 ChatGPT 会话时选择“静默后台”或“桌面兼容”。桌面端、手机端和工作流目标均有选择入口；ChatGPT 的新建偏好会单独记忆，未设置时使用桌面兼容。

本轮交付源码、隔离构建和验证工具，未执行停止、重启、替换、发布或安装操作。旧版不会因源码变化自动出现新入口。实施过程见[双通道计划](plans/2026-10-27-chatgpt-dual-transport-plan.md)。

完整复审发现的七组 P2 已修复并完成针对性复验，审后 `release-reviewed` 独立候选已构建并校验通过。`release-final/linger.exe` 保留为含已知问题的首轮基线，不用于切换；新候选尚未部署。

## 选择通道

| 通道 | 运行方式 | 本机准备 |
|---|---|---|
| 静默后台 | Linger 管理独立原生 `app-server`，直接发送文本和图片、接收事件，不操作客户端输入框 | 已安装兼容的原生引擎，并有可用的 ChatGPT 登录；首回合前完成原生及 Linger MCP 就绪检查 |
| 桌面兼容 | 沿用现有桌面输入、模型、决策和停止流程 | 原桌面客户端和现有调试连接可用 |

旧会话缺少通道字段时始终按桌面兼容处理。普通静默故障及发送结果不明时不会自动改走桌面发送。

如果原线程已由官方桌面客户端持有，独立原生引擎在 `thread/resume` 收到准确的 `already has an active writer` 拒绝后，Linger 通过本机协调 IPC 找到该线程的唯一 owner，发送、设置、审批与停止交给它执行；独立 SDK 仅用 `thread/read`、`thread/turns/list` 核对历史。会话仍为 `silent`，原 thread ID、图片、模型偏好与投递 ID 保留，不抢占写入锁、不操作桌面输入框。owner 未找到、线程/提供方不匹配或协议不可用时停止发送，不自动改走桌面通道。回执丢失后按持久化 client ID 核账，禁止盲目重发。后台 IPC 是客户端内部的版本化接口，客户端升级后必须重跑兼容验证。

手动换号后，可在原 Linger 会话发送新消息。若历史确认最后一轮因额度耗尽结束，且桌面仍持有原线程的锁、协调端点不存在，Linger 会用新账号从该已结束回合续接，保留历史和本地会话，底层 Codex 线程 ID 随之更新。这个流程只提交本次消息，旧投递保留原回执。

项目分组创建也使用同一个新建弹窗：PC 在分组的“在此项目新建会话”操作中打开，手机点击分组“＋”；两端都会预选该项目，并提供“静默后台／桌面兼容”选择。取消不会创建会话，通道偏好与普通新建共享。

2026-10-28 补齐了 PC 分组入口此前直接创建桌面兼容会话的遗漏。此项属于后续源码修复，前述 `release-reviewed` 候选未包含该修改，需重新构建后才能在安装版生效。

静默后台复用本机现有 ChatGPT 登录，不复制 token；Linger 不直接改写全局登录或配置文件。普通会话有自己的进程 owner，不套用开发团队任务的限制配置。登录类型、OpenAI 提供方或必要能力不匹配时返回错误，不回退到 API key。

静默后台的独立引擎在创建和恢复线程时显式使用 `permissions: ":danger-full-access"` 与 `approvalPolicy: "never"`，并核验响应中的沙箱、审批策略及可用的 profile 标识。共享 owner 接入和每次发送前均重新核验权限；空闲且受限时仅更新权限设置，保留模型、指令和其他线程设置，等待快照确认后再发送。原线程运行中时不修改其权限；设置被拒绝、被忽略或无法确认时明确报错，不发送用户消息。确认结果记录在 `chatgptAppliedPermissions` 中。此修改需要重新构建并重启 Linger 后生效；已运行的线程不会热更新。

```mermaid
flowchart LR
    A[新建 ChatGPT 会话] --> B{选择通道}
    B -->|desktop| C[原桌面兼容流程]
    B -->|silent| D[独立原生 owner]
    D --> E[持久 thread 与事件]
    D --> F[Linger MCP 精确会话绑定]
    E --> G[现有桌面和手机消息界面]
    F --> G
```

## 发送、核对和停止

每次新提交具有独立的投递 ID；相同文字也可以是两个不同的新意图。忙态队列重试、网络断开后的核对和首句受理不明，继续使用原会话及原投递 ID。

出现“结果未知”或待核对提示时：

1. 保留原会话和待核对项，使用界面核对入口查询原回执。
2. 不另建会话或重新上传同一图片来试探是否发送成功。手机刷新后保留轻量回执，核对仅执行 GET，不重复上传图片。
3. 已确认受理的投递只补确认，不再发送，也不将旧问题投进下一次 MCP 等待。无法确认时继续保留未知状态，先检查原会话。

停止会中断准确的活动回合，或收束 Linger 自己拥有的原生进程树。批量停止也包含仍在写入、尚未收到 ACK 的静默 owner；空草稿停止不启动原生引擎。

本地进程已停止和远端已确认停止是不同事实。回执未知时，Linger 可以完成本地清理，但会保留远端结果未知的记录；不能据本地清理推断远端从未执行。

## 文件审批与历史预览

静默文件审批显示 SDK 报告的路径、变更类型和完整 diff，并绑定准确的 thread、turn、item。patch 更新后旧审批卡失效。详情缺失或超过 256,000 字符时禁用确认，仍可拒绝；合法的空 diff、空白 diff 与缺失详情分别处理，不把截断内容当作完整预览。长 diff 可独立滚动，审批按钮保持可达。

文件历史保留 SDK 的 `FileChange`/`patchUpdated` 事实，跨回合、重启后仍可读取。批准只表示允许操作，不等于文件已应用；展示保留实际原生状态。Linger 不读取当前工作区文件来冒充历史内容，也不改写 SDK 全局 rollout。

补充历史由 Linger 自己持久保存并与 live/archive 记录去重合并；单项上限 2 MiB，历史最多 128 项、合计 8 MiB。内部补充记录不进入普通桌面或手机状态帧。审批和真实历史预览的分阶段证据见下表。

## 工作流

工作流编辑器在电脑端支持静默后台时，默认给新建的 ChatGPT 专用会话选择「静默后台」。计划、文本和 Review 也可选「桌面兼容」，执行代码须用静默后台。绑定已有会话时以该会话实际通道为准，旧模板中未指定通道的专用会话仍按桌面兼容处理。

静默步骤检查原生引擎、登录和 MCP，不要求桌面 CDP；桌面步骤继续原有预检。混合工作流只要包含桌面步骤，仍需满足该步骤的桌面条件。结果交接、完成证据、停止和投递核对均经过同一工作流调度器。

## 维护契约

- 创建参数 `transport` 可省略，允许 `desktop`、`silent`，省略为 `desktop`；非法值拒绝。
- 会话持久字段为 `extra.chatgptTransport`，缺失按 `desktop`；原有 `chatgpt` 平台及消息/文件预览协议保持使用。
- 稳定 `deliveryId` 贯穿桌面提交、工作流 dispatch 和原生账本；手机现有 `requestId` 与持久 outbox ID 参与核对。不要以正文相等作为幂等依据。
- Linger MCP 使用 `LINGER_BIND_ID` 绑定会话，首回合等待必需 MCP 就绪。只按实际原生 thread ID 关联，不靠桌面来源标签猜测归属。
- 原生 owner 仅管理自己创建的进程。排查时保留 receipt、delivery ledger、thread/turn 和原始事件，先核对事实再处理未知投递。

## 隔离验证

所有 host 验证使用 Debug 构建、自有 fresh profile、私有 bridge 和受保护的本机控制入口。不要将测试指向当前运行 profile。Release 不包含 `--workflow-host` 测试入口；调试故障注入也只在受控 host 初始化时启用。

在仓库根目录运行，`$testBinary` 指向本次自有隔离 Debug 产物：

```powershell
$testBinary = 'C:/path/to/isolated/debug/linger.exe'
$nativeExecutable = 'C:/path/to/native/codex.exe'
node tools/chatgpt-dual-transport-ui-smoke.cjs
node tools/chatgpt-file-change-preview-ui-smoke.cjs
python tools/chatgpt-dual-transport-fault-smoke.py --binary $testBinary
python tools/chatgpt-dual-transport-batch-stop-smoke.py --binary $testBinary
python tools/chatgpt-dual-transport-workflow-smoke.py --binary $testBinary
python tools/chatgpt-file-change-native-smoke.py --binary $testBinary
```

以上故障与工作流专例使用协议夹具及真实私有 Linger MCP，不消耗模型回合。下面第一条只做真实 HTTP/草稿的零模型检查；第二条加 `--live`，才会创建自有原生线程并使用现有账号完成真实模型验收：

```powershell
python tools/chatgpt-dual-transport-live-check.py --binary $testBinary --out .linger-recon/dual-transport-implementation/live-check
python tools/chatgpt-dual-transport-live-check.py --binary $testBinary --native-executable $nativeExecutable --out .linger-recon/dual-transport-implementation/live-check --live
```

主真实验收默认检查图片、MCP、恢复及工作流；只有显式加 `--include-file-check` 才插入文件审阅项。独立文件审批专例仅允许自有 fixture 中的一次 patch，严格核对路径和 diff 后才确认；需要明确指定已安装的原生可执行文件：

```powershell
python tools/chatgpt-dual-transport-file-live-check.py --binary $testBinary --native-executable $nativeExecutable --out .linger-recon/dual-transport-implementation/file-live-check
```

Rust 模块检查可分别执行：

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --bin linger platforms::chatgpt_native::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger workflows::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger mobile::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger mobile::reply_receipts::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger platforms::chatgpt_mirror::archive::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger platforms::chatgpt_mirror::tests -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger commands::data::tests::public_session_projection_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --bin linger desktop_state::tests -- --test-threads=1
```

## 验证状态（2026-10-27）

证据根目录为 `.linger-recon/dual-transport-implementation/`。夹具、静态审查和真实模型验收分别记录，不互相替代。

| 检查 | 已确认结果 | 证据 |
|---|---|---|
| 基础桌面/手机/工作流 UI | 第五构建 27/27 通过；包含稳定投递 ID、首句保留及手机 GET 核账 | `ui-tests/result.json` |
| 文件审批 UI | 16/16 通过；包含完整 diff、空/缺失详情、超限限制和长 diff 操作 | `file-change-preview-ui-tests/run-1793078125096/result.json` |
| 桌面兼容回归 | 5/5 通过；桌面、创建发送、模型、决策和恢复的 VM/独立 Edge 夹具 | `desktop-compat-tests/run-1793076209431/result.json` |
| 原生故障回归 | 第五构建 16/16 通过；覆盖丢 ACK、恢复、环境清理及停止 | `fault-final/run-42637d0b3c/result.json` |
| 批量停止 | 第五构建 3/3 通过；包含未受理 owner、显式 ID 与空闲/已停/删除排除 | `batch-stop-tests/run-8d0f6058f2/result.json` |
| 双 Text 私有 MCP | 第五构建通过；同一 silent session、一次 SDK `turn/start`、两次 dispatch 正确交接，run succeeded | `workflow-mcp-tests/run-05b3f2e797/result.json` |
| 首轮 Rust 八组 | 185/185 通过：native 16、workflow 52、mobile 78、receipts 3、archive 14、liveReader 14、projection 1、desktopstate 7 | `rust-tests-delivery/result.json` |
| 真实基本链路 | 早期真实图片、两次 MCP 续聊、队列、停止及重启已有通过证据 | `live-final/run-9900f628c2/` |
| 真实双 Text 工作流 | 无 CDP、同一 silent 会话、准确 dispatch 和 artifact 通过 | `live-final/run-9900f628c2/workflow-live-result.json` |
| 第四构建真实文件审批 | 一项自有 patch 的完整可审详情、准确单次确认、原生完成、文件内容和 FileChange facet 通过；当时历史正文预览失败 | `file-live-fourth/run-d9a3a872d6/result.json` |
| 第五构建真实记录复验 | 7/7 通过；复用上项已完成真实记录，正文完整、路径/修订约束、去重、重启和手机缓存裁剪均通过，无新模型回合 | `file-preview-fifth.json` |
| 文件协议深层夹具 | 第六 Debug host 7/7 通过；含准确绑定的完整文件 artifact 预览正例，host 已退出 | `file-change-native-tests/run-321f7b61f0/result.json` |
| 首轮定向代码复审 | PASS，8/10；后续完整复审另见下节 | 实施计划中的复审记录 |
| 首轮 Release 基线 | 标准 Release 构建及六项产物检查通过；后续完整复审发现已知问题，暂不建议切换 | `release-provenance.json` |
| 首轮交付时实例检查 | 当时 PID、启动时间、路径及原可执行文件哈希保持不变；仅为历史记录，不代表当前进程状态 | `running-instance-final-check.json` |

真实链路按阶段记录：早期基本会话、第四构建文件审批、第五构建复用真实历史的零模型预览验证，不能合并声称为第五构建重新运行了全部真实回合。自有 host 已退出，相关原生线程已归档，验收前后 config/auth 哈希一致；这不承诺原生 SDK 永不刷新登录状态。

手机 Rust 首次因受限环境的 socket/临时文件权限失败，随后在正常权限下使用同一已编译测试程序重跑通过；原失败记录保留，未更改断言。早期故障、CDP 预检失败和预览失败记录也保留；夹具的附件 ready 时序及控制 nonce 重放问题修复后沿用原断言重跑。

## 完整复审与修复

后续完整复审关闭了以下七组 P2 问题。最终只读复审 B 为 PASS（9/10），无待修项；原 A/B 失败记录及早期候选保留。

| 编号 | 修复后的行为 |
|---|---|
| R1 断线恢复 | ACK 后断线读取完整权威历史，按准确 turn/user 和 SDK 最终回答阶段恢复，不把客户端 ID 当成服务器 ID。后续 MCP 结果须有 requestId/sessionId 归属证据；无法确认进入待核对，不猜成最终回答或确定失败。 |
| R2 镜像增量 | profile/session/thread 身份、源代次与重置下界共同约束单调 cursor；换源或截断后正确更新单卡。桌面和手机在历史停滞时不进行忙轮询。 |
| R3 Windows 客户端重启 | 每个私有静默引擎由独立进程持有。客户端恢复后核对原线程和回合，接回原 MCP 等待与待审批请求。客户端离线时完成的回合从 SDK 历史恢复，用户消息不会重发。独立引擎和 MCP 等待的重连窗口为 5 分钟。 |
| R4 桌面队列和草稿 | FIFO 和 unknown 项阻止后项绕行。入队持久化失败保留草稿且不发 IPC；unknown 沿原 ID 核账，ACK 后存储失败只清本地账。创建后首句失败可恢复同会话原稿和图片，并核对会话、空编辑器及渲染时序，避免覆盖后来输入或复活已撤回项。 |
| R5 停止目标 | 两端使用权威 `stoppableSessionIds` 识别 sending/unknown；当前客户端、全部及选定会话的停止范围正确。 |
| R6 手机 outbox | UI ID 与 delivery ID 分离，queued/sending/unknown 持久保存；重启将 sending 转为 unknown，仅 GET 原 ID 核账，不编辑、hold 或自动重放。确认后精确移除原项再处理后项；用户队列操作遇持久化失败会回滚，关闭同步门禁覆盖所有 flush。 |
| R7 创建中的切换 | 创建请求捕获原 engine、通道、内容、投递 ID 和 owner callback，迟到响应不污染新输入框。已绑定首句附件不能被隐式移除，普通草稿仍可编辑。 |

本轮没有新增真实模型回合；使用只读真实 SDK 历史、私有 Node 协议夹具及真实生产 HTTP/桥验证。

| 审后检查 | 结果与边界 | 证据 |
|---|---|---|
| 真实 SDK 历史只读核验 | 两项通过，无新 turn，auth/config 哈希一致 | `followup-review/sdk-history-probe/result.json`、`followup-review/sdk-mcp-history-probe/result.json` |
| 新 JS 专项 | 12 组分批覆盖；最后 early-active 竞态单独 1/1 通过，不宣称最后一次完整 12 组全跑 | `reviewed-ui-tests/run-1793082968916/result.json`、`run-1793085407063/result.json`、`run-1793085939907/result.json` |
| 旧 helper 离线兼容 | 8/8 通过 | `reviewed-ui-tests/offline-outbox-snapshot-result.json` |
| native/私有手机 HTTP | 完整 8/8 通过，所有自有 host 已退出 | `reviewed-native-tests/run-76281193a7/result.json` |
| 精确 Rust 回归 | 分项最终 18/18 通过：新增 native 2、archive 2、mobile 3，既有队列 7、workflow 4；首次 mobile 夹具缺目录的失败保留，复跑 3/3 通过 | `followup-review/rust-targeted/result.json`、`mobile-reviewed-rerun.log`、`mobile-reviewed-rerun.exit`（同目录，exit 0） |
| 标准 UI | 固定输入的早阶段双通道 30 项及文件 16 项通过；后续存储与草稿改动由上述专项覆盖 | `followup-review/ui-standard.log`、`followup-review/ui-file.log` |

附件、存储、stale 标记和早期 active-frame 的修前失败记录保留；最后竞态的修前记录为 `reviewed-ui-tests/run-1793085521361/result.json`，修复未放宽原断言。最终 JS 通过静态服务加载固定快照验证，不能声称旧 Debug PE 已嵌入最后的前端微调。

复现审后专项可运行：

```powershell
$reviewSource = 'C:/path/to/fixed/source-snapshot'
node tools/chatgpt-reviewed-regression-smoke.cjs --source-root $reviewSource
python tools/chatgpt-reviewed-native-smoke.py --binary $testBinary
```

JS 的 `--source-root` 指向要审查的固定源码；Python `--binary` 使用自有隔离 Debug host，只运行 fake SDK，不调用真实模型。省略 `--case` 才运行完整八组。

已验隔离产物如下。第六构建只为测试 host 补齐主入口已有的 artifact 初始化，不改变 Release 产品逻辑。

| 产物 | SHA256 |
|---|---|
| `debug-fifth/linger.exe` | `8B25BE68E6B2C781CFA27511593C4119C9C4B9D62EFB112FE7E2F485E6DD7F54` |
| `debug-sixth/linger.exe` | `35E208FA5FD2021EE6E9E1E73D1BF3D7614DBB0E51F593F6162618A04EC46FED` |
| `release-final/linger.exe`（首轮基线，含后续复审发现的问题，不可据此切换） | `BD8A7FEFD6151B5E04FDCC9342E856CE9BAE9D48B3A42AE854E8BC93835AF9CF` |
| `release-reviewed/linger.exe`（审后独立候选） | `11E7752A9B0AF841C6468492FCDA629CE71733239F16D3491F0ACADDCA5B20CC` |

首轮 Release 基线为 37,724,672 字节，使用仓库标准配置 `opt-level=3`、thin LTO、`codegen-units=1` 构建。469 个构建输入在编译前后保持一致，旧汇总见 `verification-summary.json`；它不是审后候选。

审后候选从 725 个固定输入构建，清单 `followup-review/source-input-manifest-reviewed.json` 的 SHA256 为 `F8BDF12341DBDD6B96F6CA39239539FB4C8F46B603D08068B4A6F36EF15BFCA8`。快照包含已有工作区内容，不代表本功能的改动归属。

审后标准 Release 构建用时 8 分 29 秒，产物 37,929,472 字节；构建退出码、Windows PE、x64、GUI 子系统、测试入口排除和 725 项构建输入未变共六项检查全部通过，见 `followup-review/release-reviewed-provenance.json`。本轮未重跑真实模型场景，前述真实模型记录保留为历史证据。

源对比按时间区分：10 月 27 日的 474 项产品输入与快照一致；10 月 28 日最终对比发现 `antigravity_desktop.rs` 和 `antigravity_desktop_ui.js` 两项外部编辑，0 项缺失，ChatGPT 相关输入未变。审后候选仍严格对应已校验的 725 项固定快照，未纳入或覆盖这两项外部编辑，见 `followup-review/live-source-final-comparison.json`。

本次未执行停止、重启或替换操作，候选均为独立产物。默认可执行文件本轮构建前后哈希一致，见 `followup-review/runtime-reviewed-final-check.json`；首轮 PID 已无法在本轮验证，不能据此断言当前存在同一运行实例。

## 与 ChatGPT 同步归档和删除

Linger 按所属 Codex 配置和线程 ID 核对状态。桌面和手机共用 Linger 后端的判断。确认归档后，会话移入「已归档和不可用」，仍可查看历史。点「恢复原会话」会恢复同一个 Codex 线程。收到明确的删除事件后，Linger 移除本地聊天历史和执行镜像并保留待处理草稿。未收到删除事件时，持续查不到原线程会显示为「不可用」，保留本地历史。

归档和删除会暂停自动回复和关联工作流。恢复后的首次提交由用户发起。归档前已经排队的内容需要手动发送。已交给原生后端但尚未确认的消息继续按原投递 ID 核对回执。已删除会话中的草稿或已确认尚未投递的待发内容，可以复制到一个可编辑的新会话。
