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
  <strong>開源的 AI 程式設計 Agent 本地指揮中心。</strong><br/>
  將 Cursor、Claude Code、ChatGPT、Antigravity、Kiro 與 Grok 統一收入一個本地優先的收件匣——手機隨時回覆、跨用戶端一鍵轉移恢復工作階段，離開電腦也能持續推進任務。
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">官方網站</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">下載安裝檔</a> ·
  <a href="#features">特色功能</a> ·
  <a href="#how-it-works">運作原理</a> ·
  <a href="#getting-started">快速開始</a>
</p>

---

AI 程式設計 Agent 很快——直到你離開座位時它停下來提問、重構到一半遇到額度限制，或把上下文分散在多個應用程式中。

**Linger 解決這些問題。** 每個等待回覆的輪次都會即時彙整到桌面收件匣並同步到手機。輕點回覆、一鍵將進行中的對話無損轉移到另一個 AI 用戶端接續，或啟用工作階段自治持續推進——全部運行在你的本機，無雲端鎖定。

---

<a id="features"></a>
## 特色功能

### 1. 跨用戶端工作階段轉移恢復 —— 永不中斷開發節奏
支援 Cursor、ChatGPT、Claude Code、Antigravity、Kiro、Grok CLI 與 Grok Bot 等 7+ 用戶端一鍵轉移，自動提取原生對話記錄並脫敏金鑰，依目標權限自適應採用檔案引用或分段內聯投遞，桌面與手機皆可操作。詳見 [docs/session-handoff.md](../session-handoff.md)。

### 2. 手機隨身遙控與自託管 E2EE 中繼
區網 Wi-Fi 即開即用，也可自行部署輕量 Node.js 中繼（`relay/`）實現端對端加密的遠端存取。詳見 [relay/README.md](../../relay/README.md)。

### 3. 統一收件匣，相容所有 MCP Agent
透過標準 `wait_for_user_input` MCP 工具與 `127.0.0.1` 本機橋接，零編輯器修補，重啟後記錄與設定完整保留。

### 4. 無人值守自治與跨用戶端工作流
設定目標、護欄與自動回覆，並可串聯多個 Agent 分工協作，全程本機稽核留痕。

### 5. Rust + Tauri 2 原生速度，100% 本地優先
提供 macOS 與 Windows 原生安裝檔，所有對話與 SQLite 資料完全保留於本機。

---

<a id="how-it-works"></a>
## 運作原理

Agent 呼叫 `wait_for_user_input` → Linger 經由 `127.0.0.1` 接收並保存記錄 → 你在桌面或手機回覆，Agent 立即恢復執行。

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

## 環境需求

- macOS 或 Windows · Node.js 20+ · 任意支援 stdio MCP 的 AI 程式設計 Agent（無需雲端帳號）。

---

<a id="getting-started"></a>
## 快速開始

- **下載安裝檔**：[GitHub Releases](https://github.com/MoveBricksBee/linger/releases/latest) · [linger.thinkerly.cn](https://linger.thinkerly.cn/)
- **從原始碼執行**：`cargo install tauri-cli --version 2.11.4 --locked && cd src-tauri && cargo tauri dev`

---

## 文件與授權

[跨用戶端轉移](../session-handoff.md) · [自治](../session-autonomy.md) · [工作流](../cross-client-workflows.md) · [貢獻指南](../../CONTRIBUTING.md) · [MIT License](../../LICENSE)
