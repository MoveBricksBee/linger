# 跨客户端会话转移恢复

会话转移恢复支持在 Linger 已接入的全部 7 个客户端之间互相转移并接续（包括同一客户端内部）：ChatGPT（桌面版 / 静默后台）、Cursor、Grok CLI、Grok Bot、Claude Code、Antigravity、Kiro（CLI / IDE）。

## 入口与同步

- **桌面端**：点击会话工具栏的「转移恢复」。转移完成后会自动切到目标会话及对应的客户端分类。
- **手机端**：在会话顶栏点「⋯ → 转移恢复」。手机和桌面共用同一个后端状态机和进度记录，关闭页面不影响执行。
- **旧队列迁移**：桌面端升级后启动时，会自动把旧版 `localStorage` 待发队列中残留的 `restore` 任务幂等迁移到后端，并保留普通文本/图片草稿不变。

## 三种接续方式

1. **整理源会话上下文并接续（离线·推荐）**：优先读取源客户端原生记录（Cursor SQLite 气泡库、ChatGPT Rollout JSONL、Antigravity 原生日志、Grok CLI `updates.jsonl`、Grok Bot 静默日志、Claude Code JSONL），剥离系统提示脚手架、脱敏密钥与内联 base64 图片，并保留工具/命令活动摘要；读不到原生记录时自动回退 Linger 本地消息。
2. **导出 Linger 对话上下文并接续（离线）**：直接导出 Linger 本地保存的对话消息。
3. **先写摘要再转移（由当前助手总结）**：
   - 源会话支持写本地文件时，在固定导出目录创建占位摘要 `.md` 并请当前助手覆写；等待本轮结束（MCP 新 wait 或原生/CLI 回合完成）且核对文件 SHA-256 相对占位变化后再投递。
   - 源会话没有本地文件写权限时（例如未绑定项目的 ChatGPT 或 Grok Bot），请助手在回复中直接输出结构化摘要，本轮结束后由 Linger 归档到导出目录并投递。
   - 超时后自动进入「待确认摘要」，支持人工点「我已确认写完」继续投递或取消。

## 固定导出目录与内联切换

- 交接归档继续保存在固定导出目录（`transferContextExportDir`；桌面未配置时在开始转移前选择，手机端未配置时自动落盘到电脑端应用数据目录下的 `handoff-exports/`）。
- 目标客户端具备 `any_local` 权限（Cursor、Antigravity、Claude Code、Grok CLI、Kiro CLI），或 `workspace` 权限且固定导出目录位于目标项目目录内时，直接向目标发送文件绝对路径引用。
- 目标客户端为 `none` 权限，或为 `workspace` 权限但固定导出目录在目标项目之外时，内容自动改为**内联发送**（仍在导出目录保留归档），并在预览中明确标注「已内联」。内联正文超过 80,000 字符时自动分段顺序投递，并提示可改用「先写摘要再转移」。

## 目标模式：选择已有会话 / 自动新建会话

- **选择已有会话**：按 7 个客户端分组展示当前可用会话，直接将上下文投递到已有会话中。
- **自动新建会话**：支持将当前会话转移到新的客户端并自动创建新会话（即使该客户端当前没有任何已有会话）：
  - **支持客户端**：ChatGPT（可选桌面版 / 静默后台）、Cursor（需目标项目目录已有在线 Cursor 窗口，创建时自动补齐 `.cursor/rules/linger.mdc`）、Claude Code、Grok CLI、Antigravity、Kiro（可选 Kiro CLI / Kiro IDE，默认沿用 `sessionClientDefaults`），以及 Grok Bot（为当前账号下尚未建立 Linger 会话的 Agent 自动建绑；若所有 Agent 均已有会话则提示切回「选择已有会话」）。
  - **工作区与参数**：默认继承源会话工作区，桌面端和手机端均支持从已知项目目录列表快速切换，桌面端还支持选择任意本机文件夹；折叠区提供可选的模型 / 模式 / 思考强度配置（默认沿用目标客户端设置）。
  - **创建时机与防孤儿保障**：
    - 离线整理 / 导出 Linger 对话模式在导出归档落盘后立即自动新建目标会话并投递；创建失败时源会话保持原样。
    - 「先写摘要再转移」模式在开始前做完整前置校验，待源会话摘要写完校验通过后再创建新目标会话（避免等待摘要期间取消留下空白会话）；若摘要已保存但创建目标会话失败，支持通过「重试创建目标会话」无损续接，无需重写摘要。
  - **幂等与重启恢复**：同一 `operationId` 重放绝不重复建会话；应用在 `creating_target` 阶段意外重启后会收敛为失败待核对状态，避免重启循环建会话。

## 目标可用性与规则门禁

- 规则校验按**目标会话**分别计算，不再用全局 Cursor 规则拦住其他客户端：
  - 目标为 Cursor 时，检查目标工作区的 `.cursor/rules/linger.mdc`；缺失时置灰并可一键「写入规则」。
  - 目标为 Antigravity / Grok CLI / Claude Code 时，存在对应规则文件则附带路径，不存在也不阻断。
  - 目标为 ChatGPT / Grok Bot / Kiro 时，不要求规则文件，提示词中也不再要求 `wait_for_user_input`。
- 被工作流或「按目标执行」托管占用、已有进行中转移、未绑定 Agent（Grok Bot）、未登录（ChatGPT）、已关闭或存在待处理决策卡的会话会自动置灰并显示具体原因。
- 离线的 Cursor MCP 目标仍可选择：交接任务会挂在后端等待队列，待目标发起下一次 `wait_for_user_input` 时自动投出，不再仅写本地系统消息。

## 可靠性与持久化

- 状态持久化在应用数据目录 `session_handoff.db`（SQLite WAL + `synchronous=FULL`），包含任务状态、修订号、幂等 `operationId` 与事件审计日志。
- 每次投递携带稳定 `deliveryId`（`handoff:<handoffId>` 或分段 `handoff:<handoffId>:part:<n>`）。
- 投递结果未知（或重启时处于投递中）会进入 `delivery_unknown`，**绝不自动重发**；可通过「核对回执」查询原生回执，或人工确认「已送达 / 未送达，重试」。
- 转移完成后沿用既有收尾策略：目标继承源标题、源标题追加「（已转移）」、关闭源会话挂起的等待并停用源会话的旧固定自动回复，不强行中断原生正在进行的回合。

## 接口

- 桌面命令：`session_handoff_request({ request })`
- 手机鉴权接口：`GET/POST /api/session-handoff`
- 操作（`op`）：`preview`、`start`、`status`、`reconcile`（含 `retry_create_target`）、`cancel`、`write_rules`、`compose_models`、`migrate_legacy`
