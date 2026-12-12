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
  <strong>Trung tâm điều khiển cục bộ mã nguồn mở cho các AI coding agent.</strong><br/>
  Hợp nhất Cursor, Claude Code, ChatGPT, Antigravity, Kiro và Grok vào một hộp thư cục bộ — trả lời từ điện thoại, chuyển tiếp phiên làm việc giữa các ứng dụng chỉ với một cú nhấp và không phụ thuộc đám mây.
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">Trang chủ</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">Tải xuống</a> ·
  <a href="#features">Tính năng nổi bật</a> ·
  <a href="#how-it-works">Cách hoạt động</a> ·
  <a href="#getting-started">Bắt đầu nhanh</a>
</p>

---

<a id="features"></a>
## Tính năng nổi bật

- **Cross-Client Session Handoff** — Transfer live sessions across 7+ clients (Cursor, ChatGPT, Claude Code, Antigravity, Kiro, Grok CLI & Bot) with automatic native transcript extraction, secret redaction, and adaptive file/inline delivery. ([docs/session-handoff.md](../session-handoff.md))
- **Mobile Companion & Self-Hosted E2EE Relay** — Reply from your phone over LAN Wi-Fi or your own end-to-end encrypted relay (`relay/`). ([relay/README.md](../../relay/README.md))
- **One Unified MCP Inbox** — Powered by `wait_for_user_input` over `127.0.0.1` loopback with zero editor patching and durable local transcripts.
- **Unattended Autonomy & Cross-Client Workflows** — Set session goals, guardrails, smart auto-replies, and multi-agent workflows locally. ([docs/session-autonomy.md](../session-autonomy.md))
- **Rust + Tauri 2 Native Speed, 100% Local-First** — Prebuilt macOS & Windows installers; all SQLite state and transcripts stay on your machine.

---

<a id="how-it-works"></a>
## Cách hoạt động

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

## Yêu cầu

- macOS or Windows · Node.js 20+ · Any stdio MCP-compatible coding agent (no cloud account required).

---

<a id="getting-started"></a>
## Bắt đầu nhanh

- **Download**: [GitHub Releases](https://github.com/MoveBricksBee/linger/releases/latest) · [linger.thinkerly.cn](https://linger.thinkerly.cn/)
- **Run from source**: `cargo install tauri-cli --version 2.11.4 --locked && cd src-tauri && cargo tauri dev`

---

## Tài liệu & Giấy phép

- [English README](../../README.md) · [Session Handoff](../session-handoff.md) · [Session Autonomy](../session-autonomy.md) · [Workflows](../cross-client-workflows.md) · [Contributing](../../CONTRIBUTING.md) · [MIT License](../../LICENSE)
