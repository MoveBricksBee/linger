# AI 开发小组认证输入样例

当前客户端目标为 **ChatGPT 桌面客户端**，由 [selection.json](selection.json) 指向[桌面认证档案](profiles/chatgpt-desktop.json)。本目录是独立任务看板基线及外部验证资产，不接入 Linger 现有工作流，不是团队功能实现。根目录 target.json 保留为先前 Claude 档案，ACP 工具仍只读取该历史目标；它不是当前选择入口。

当前证据和专属 P0 门禁见 [ChatGPT 目标记录](../../../docs/plans/2026-10-25-ai-development-team-chatgpt-target.md)。

后续隔离实施见 [Windows 隔离记录](../../../docs/plans/2026-10-25-ai-development-team-chatgpt-isolation.md)：原生 AppContainer 的已知程序检查通过，但 ChatGPT 启动未通过；系统组件存储已修复，Windows Sandbox 已启用，系统要求手动重启后再验证离线包。仍保持 unverified；启动器读取 activationEvidence 中的重启要求，当前开机周期内拒绝启动。

Node 基线为 22.19.0。ChatGPT 使用已有桌面调试通道，不沿用 Claude ACP 结论。运行中的包为 26.1016.6573.0，系统注册包为 26.1021.3705.0，需在真实运行前冻结版本；不自动重启当前窗口。模型在真实客户端选择器中发现并在开跑前冻结，独立线程、窗口归属和原生执行隔离仍需 P0 认证。

## 准备独立 Git 项目

从 Linger 仓库根目录运行：

```powershell
node tools/fixtures/dev-team-certification/prepare.cjs
```

它只在系统临时目录创建新 Git 仓库，输出项目、外部验证目录和 baselineHead，不修改当前 Git 配置或原项目。保留该路径供核对和后续认证；不自动清理证据。

默认使用 selection.json 选择的 ChatGPT 目标；可显式传入 --target chatgpt 或 --target claude。每次准备都记录所选档案、targetId、客户端和输入哈希，不改写先前的独立输入副本。

## 检查已知输入基线

```powershell
node --test tools/fixtures/dev-team-certification/verification/baseline.checks.cjs
```

测试启动本目录已知样例代码，使用临时端口/数据目录并停止自己的子进程。无需 npm install；7 项公共行为检查应通过。

未来 priority 功能尚不存在，可查看真实业务差距：

```powershell
node --test tools/fixtures/dev-team-certification/verification/priority.checks.cjs
```

9 项目标功能检查在原始基线上预期失败；这不是已完成的团队验收。检查文件使用 .checks.cjs 命名，只按以上命令显式执行，不进入普通 node --test 的自动文件发现。AC-08 的浏览器场景和 AC-09/AC-10 的交付/团队证据仍必须补齐，不得以 API 测试替代。

要验证准备出的项目或未来候选，可在该次验证进程配置 TEAM_CERT_CANDIDATE 为候选绝对路径。真实模型产生的候选只能在通过 P0 的受限环境运行，verification 与要求由控制器只读挂载；不要把宿主上的已知样例检查当作允许任意候选在宿主运行。

任务内容和角色分工见 [固定业务要求](REQUIREMENTS.md)。

## ChatGPT 桌面预检

[只读桌面预检](../../dev-team-chatgpt-preflight.cjs)只连接已经运行的本机调试端口，读取版本、界面状态与模型选择器。不创建线程、发消息、导航、改模型或权限，也不重启应用。输出仅为元数据，线程标识做哈希，不保存聊天正文。桌面 CDP 是本项目现有接入方式，不代表官方团队控制 API 或隔离认证。

```powershell
node tools/dev-team-chatgpt-preflight.cjs --out "$env:TEMP\linger-team-chatgpt-evidence"
```

## 历史 Claude ACP 与可复用离线预检

以下保留先前目标的准备工具；当前 ChatGPT 目标无需执行 Claude 登录。Claude 2.1.152、适配器 0.95.0（Agent SDK 0.3.309、ACP SDK 2.0.1）的历史指纹见 [固定指纹与未覆盖项](acp-tooling/pinned-profile.json)。

独立工具：[ACP 元数据预检](../../dev-team-acp-preflight.cjs)、[离线隔离预检](../../dev-team-isolation-preflight.cjs)。适配器安装使用 acp-tooling/package-lock.json，在独立工具目录执行 npm ci --ignore-scripts --omit=optional；不把 node_modules 安装到 Linger 根目录。

由于省略了 SDK 可选原生包，ACP 预检必须显式提供 Claude 可执行文件；脚本会检查版本并设置 CLAUDE_CODE_EXECUTABLE，避免默认切换到 SDK 的另一份引擎。只运行 initialize 和登录状态查询，不创建会话、不发送模型提示。

离线容器采用固定 Node 镜像、非 root、只读输入/根文件系统、禁外网和资源限制，19 项环境检查与 7 项基线检查均通过（报告共 20 个布尔结果，其中一个是基线汇总）；这不是已认证的联网 AI worker。容器中的项目和验证资产为可丢弃副本，脚本只清理匹配本次 owner 标签的容器。

需要用户完成 Claude 身份授权时，可在交互 PowerShell 中运行 [专用配置目录登录助手](../../dev-team-claude-login.ps1)。该助手本轮没有被执行；它不发送模型任务，临时环境变量在退出时恢复。登录后仍需证明凭据在隔离执行环境的实际使用方式，不自动复制凭据进项目。
