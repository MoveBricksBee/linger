<p align="center">
  <a href="../../README.md">English</a> |
  <a href="README.zh-CN.md">简体中文</a> |
  <a href="README.zh-TW.md">繁體中文</a> |
  <a href="README.ko.md">한국어</a> |
  <a href="README.de.md">Deutsch</a> |
  <a href="README.es.md">Español</a> |
  <a href="README.fr.md">Français</a> |
  <a href="README.it.md">Italiano</a> |
  <a href="README.da.md">Dansk</a> |
  <a href="README.ja.md">日本語</a> |
  <a href="README.pl.md">Polski</a> |
  <a href="README.ru.md">Русский</a> |
  <a href="README.bs.md">Bosanski</a> |
  <a href="README.ar.md">العربية</a> |
  <a href="README.no.md">Norsk</a> |
  <a href="README.pt-BR.md">Português (Brasil)</a> |
  <a href="README.th.md">ไทย</a> |
  <a href="README.tr.md">Türkçe</a> |
  <a href="README.uk.md">Українська</a> |
  <a href="README.bn.md">বাংলা</a> |
  <a href="README.el.md">Ελληνικά</a> |
  <a href="README.vi.md">Tiếng Việt</a>
</p>

<p align="center">
  <img src="../../frontend/assets/linger-icon.png" alt="Linger" width="80" height="80" />
</p>

<h1 align="center">Linger</h1>

<p align="center">
  <strong>开源的 AI 编程 Agent 本地指挥中心。</strong><br/>
  将 Cursor、Claude Code、ChatGPT、Antigravity、Kiro 与 Grok 统一收入一个本地优先的收件箱——手机随时回复、跨客户端一键转移恢复会话、离开电脑也能持续推进任务。
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">官网</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">下载安装包</a> ·
  <a href="#features">特色功能</a> ·
  <a href="#how-it-works">工作原理</a> ·
  <a href="#getting-started">快速开始</a>
</p>

---

AI 编程 Agent 很快——直到你离开电脑时它停下来追问、重构到一半撞上限额墙，或者把上下文分散在五六个不同的客户端里。

**Linger 彻底解决这些问题。** 每个等待回复的 Agent 轮次都会实时汇总到本地桌面端并同步到手机。轻点即可回复，一键把进行中的会话无损转移到另一个 AI 客户端接续，或开启会话自治让任务安全推进——全部运行在你的本地电脑上，无云端锁定。

---

<a id="features"></a>
## 特色功能

### 1. 跨客户端会话转移恢复 —— 永不中断开发节奏
ChatGPT 撞上限额了？想让 Claude Code 或 Antigravity 接手 Cursor 里做到一半的重构？
- **一键跨 7+ 客户端转移**：支持 Cursor、ChatGPT（桌面与静默后台）、Claude Code、Antigravity、Kiro（CLI 与 IDE）、Grok CLI 与 Grok Bot。
- **原生记录提取与自动脱敏**：自动读取源客户端原生对话记录，清洗内部模板、脱敏 API Key 与 Token，并在本地归档干净的 Markdown 快照。
- **自适应投递**：目标客户端可读归档目录时采用零拷贝文件路径引用，否则自动切换为分片内联投递。
- **断点可恢复、手机桌面同步支持**：在桌面端或手机端（`⋯ → 转移恢复`）均可一键发起与监控。详见 [跨客户端会话转移文档](../session-handoff.md)。

### 2. 手机端随身遥控与自托管 E2EE 中继 —— 口袋里也能推进项目
离开工位也不必让 Agent 干等。
- **局域网即开即用**：同一 Wi-Fi 下手机浏览器直连 Linger，查看排版清晰的回复、代码变更并发送后续指令。
- **自托管远程中继**：将轻量 Node.js 中继（`relay/`）部署到自己的服务器，实现端到端加密的随时随地访问。详见 [中继部署指南](../../relay/README.md)。

### 3. 统一收件箱，兼容所有 MCP Agent
- **单一标准原语**：基于本地 `127.0.0.1` 回环桥接的 `wait_for_user_input` MCP 工具。
- **零编辑器侵入**：不修改、不打补丁，与你现有的编辑器和 CLI 和平共存。
- **本地持久化记录**：随时重启 Linger 或编辑器，会话记录、等待队列与 MCP 配置均完整保留。

### 4. 无人值守自治与跨客户端工作流
- **会话级自治**：设定目标、护栏与智能自动回复，忙碌时让 Agent 在可控范围内持续推进。详见 [会话自治文档](../session-autonomy.md)。
- **多 Agent 协同工作流**：串联不同客户端分工协作（例如一个写代码、另一个审查验证），全程本地审计留痕。详见 [跨客户端工作流文档](../cross-client-workflows.md)。

### 5. Rust + Tauri 2 原生速度，100% 本地优先
- 体积小、启动快，提供 macOS 与 Windows 原生安装包。
- 所有对话记录、SQLite 状态库与转移归档仅存储在你的本机磁盘，无需强制云账号。

---

<a id="how-it-works"></a>
## 工作原理

Linger 通过单一标准 MCP 工具 `wait_for_user_input` 连接各类编程 Agent：

1. **Agent 暂停等待**并通过 stdio MCP 调用 `wait_for_user_input`。
2. **Linger 桥接层**经由 `127.0.0.1` 将消息转发给桌面客户端并持久化到本地。
3. **你在桌面或手机回复**（`Cmd+Enter` / `Ctrl+Enter`），等待中的 Agent 立即收到指令继续执行。

```json
{
  "tool": "wait_for_user_input",
  "arguments": {
    "message": "Finished the refactor and all 52 tests pass. Ready to deploy?",
    "followups": ["Deploy to staging", "Review the diff first"]
  }
}
```

---

## 环境要求

- **macOS 或 Windows**（提供预构建安装包）
- `PATH` 中可用的 **Node.js 20+**（用于 stdio MCP 桥接）
- **任意支持 MCP 的编程 Agent**：Cursor、Claude Code、ChatGPT、Antigravity、Kiro、Grok 等

*（无需云账号，默认完全本地运行。）*

---

<a id="getting-started"></a>
## 快速开始

### 桌面安装包（推荐）

直接下载最新的 macOS（`.dmg`）或 Windows（`-setup.exe`）安装包：
- **GitHub Releases**：[github.com/MoveBricksBee/linger/releases/latest](https://github.com/MoveBricksBee/linger/releases/latest)
- **官方网站**：[linger.thinkerly.cn](https://linger.thinkerly.cn/)

### 接入 MCP 客户端

1. 启动 **Linger**，点击右上角 **MCP 配置**。
2. 复制生成的 JSON 配置并粘贴到编程 Agent 的 MCP 设置中。
3. 在会话中调用 `wait_for_user_input`，在 Linger 中选中该会话回复即可。

### 从源码运行

```sh
cargo install tauri-cli --version 2.11.4 --locked
cd src-tauri
cargo tauri dev
```

---

## 文档与许可

- [跨客户端会话转移](../session-handoff.md) · [会话自治](../session-autonomy.md) · [跨客户端工作流](../cross-client-workflows.md) · [自托管中继](../../relay/README.md) · [构建检查](../frontend-runtime-build.md)
- 贡献指南：[CONTRIBUTING.md](../../CONTRIBUTING.md) · 开源协议：[MIT License](../../LICENSE)
