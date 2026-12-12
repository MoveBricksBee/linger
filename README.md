<p align="center">
  <a href="README.md">English</a> |
  <a href="docs/i18n/README.zh-CN.md">简体中文</a> |
  <a href="docs/i18n/README.zh-TW.md">繁體中文</a> |
  <a href="docs/i18n/README.ko.md">한국어</a> |
  <a href="docs/i18n/README.de.md">Deutsch</a> |
  <a href="docs/i18n/README.es.md">Español</a> |
  <a href="docs/i18n/README.fr.md">Français</a> |
  <a href="docs/i18n/README.it.md">Italiano</a> |
  <a href="docs/i18n/README.da.md">Dansk</a> |
  <a href="docs/i18n/README.ja.md">日本語</a> |
  <a href="docs/i18n/README.pl.md">Polski</a> |
  <a href="docs/i18n/README.ru.md">Русский</a> |
  <a href="docs/i18n/README.bs.md">Bosanski</a> |
  <a href="docs/i18n/README.ar.md">العربية</a> |
  <a href="docs/i18n/README.no.md">Norsk</a> |
  <a href="docs/i18n/README.pt-BR.md">Português (Brasil)</a> |
  <a href="docs/i18n/README.th.md">ไทย</a> |
  <a href="docs/i18n/README.tr.md">Türkçe</a> |
  <a href="docs/i18n/README.uk.md">Українська</a> |
  <a href="docs/i18n/README.bn.md">বাংলা</a> |
  <a href="docs/i18n/README.el.md">Ελληνικά</a> |
  <a href="docs/i18n/README.vi.md">Tiếng Việt</a>
</p>

<p align="center">
  <img src="frontend/assets/linger-icon.png" alt="Linger" width="80" height="80" />
</p>

<h1 align="center">Linger</h1>

<p align="center">
  <strong>The open-source command center for AI coding agents.</strong><br/>
  Unify Cursor, Claude Code, ChatGPT, Antigravity, Kiro, and Grok into one local-first inbox — reply from your phone, hand off live sessions across clients, and keep agents shipping while you step away.
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">Website</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">Download</a> ·
  <a href="#signature-features">Signature Features</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#getting-started">Getting started</a>
</p>

---

AI coding agents are fast — until they stop to ask a question while you're away from your desk, hit a quota wall mid-refactor, or scatter your work across five different apps.

**Linger fixes that.** Every waiting agent turn lands in one native desktop inbox and mirrors to your phone in real time. Reply with a tap, transfer a live conversation straight into another AI client without losing context, or let session autonomy keep the task moving — all locally on your machine, with zero cloud lock-in.

---

## Signature Features

### 1. Cross-Client Session Handoff — *Never Lose Momentum Again*
Hit a rate limit in ChatGPT? Want Claude Code or Antigravity to finish a refactor started in Cursor?
- **One-click transfer across 7+ clients**: Cursor, ChatGPT (Desktop & Silent), Claude Code, Antigravity, Kiro (CLI & IDE), Grok CLI, and Grok Bot.
- **Native transcript extraction & redaction**: Automatically reads the source client's native history, strips internal boilerplate, redacts API keys/tokens, and archives a clean Markdown snapshot on disk.
- **Adaptive delivery**: Uses zero-copy file references when the target client can read the archive directory, or automatically switches to chunked inline delivery when it cannot.
- **Crash-safe & mobile-ready**: Trigger and monitor handoffs from either desktop or phone (`⋯ → 转移恢复`). See [docs/session-handoff.md](docs/session-handoff.md).

### 2. Mobile Companion & Self-Hosted E2EE Relay — *Ship from Your Pocket*
Walk away from your laptop without stalling your agents.
- **Instant LAN access**: Open Linger on your phone over local Wi-Fi to read formatted replies, inspect diffs, and send follow-ups.
- **Self-hosted remote relay**: Deploy the lightweight Node.js relay (`relay/`) on your own server for end-to-end encrypted access from anywhere. See [relay/README.md](relay/README.md).

### 3. One Unified Inbox for Every MCP Agent
- **Single standard primitive**: Powered by the MCP tool `wait_for_user_input` over a local `127.0.0.1` loopback bridge.
- **Zero editor patching**: Works cleanly alongside your existing editors and CLIs without modifying their binaries.
- **Persistent local transcripts**: Restart Linger or your editor anytime — your sessions, pending waits, and MCP config stay intact.

### 4. Unattended Autonomy & Cross-Client Workflows
- **Session-level autonomy**: Define goals, guardrails, and smart auto-replies so agents keep progressing safely while you're busy. See [docs/session-autonomy.md](docs/session-autonomy.md).
- **Multi-agent workflows**: Chain tasks across different clients (e.g., draft in one agent, review and verify in another) with full local audit trails. See [docs/cross-client-workflows.md](docs/cross-client-workflows.md).

### 5. Native Rust + Tauri 2 Speed, 100% Local-First
- Tiny footprint, instant startup, native macOS & Windows installers.
- Every transcript, SQLite database, and handoff archive stays strictly on your computer. No mandatory cloud account.

---

## How it works

Linger connects to coding agents through a single MCP tool — `wait_for_user_input`:

```json
{
  "tool": "wait_for_user_input",
  "arguments": {
    "message": "Finished the refactor and all 52 tests pass. Ready to deploy?",
    "followups": ["Deploy to staging", "Review the diff first"]
  }
}
```

1. **Agent pauses** and calls `wait_for_user_input` over stdio MCP.
2. **Linger Bridge** forwards the call over `127.0.0.1` to the desktop app and saves the transcript locally.
3. **You reply** from desktop or phone (`Cmd+Enter` / `Ctrl+Enter`), and the waiting agent resumes immediately with your instructions.

---

## What you need

- **macOS or Windows** (prebuilt installers available)
- **Node.js 20+** on your `PATH` (for the stdio MCP bridge)
- **Any MCP-capable coding agent**: Cursor, Claude Code, ChatGPT, Antigravity, Kiro, Grok, or any client supporting stdio MCP servers

*(No cloud account is required; everything runs locally by default.)*

---

## Getting started

### Desktop App (Recommended)

Download the latest macOS (`.dmg`) or Windows (`-setup.exe`) installer:

- **GitHub Releases**: [github.com/MoveBricksBee/linger/releases/latest](https://github.com/MoveBricksBee/linger/releases/latest)
- **Official Website**: [linger.thinkerly.cn](https://linger.thinkerly.cn/)

### Connect an MCP client

1. Launch **Linger** and open **MCP 配置** in the top-right corner.
2. Copy the generated JSON snippet into your coding agent's MCP server configuration.
3. Start a session and let the agent call `wait_for_user_input`. Select the session in Linger and reply.

### Run from source

Install **Node.js 20+**, **Rust stable**, **Tauri CLI 2** (`2.11.4`), and the [Tauri platform prerequisites](https://v2.tauri.app/start/prerequisites/):

```sh
cargo install tauri-cli --version 2.11.4 --locked
cd src-tauri
cargo tauri dev
```

To build a standalone installer for your platform:

```sh
cd src-tauri
cargo tauri build
```

The standalone profile is the default (**Linger Standalone**), stores its data in `com.linger.app.standalone/standalone`, and does not install client patches.

---

## Documentation

- [Cross-Client Session Handoff](docs/session-handoff.md) — Transferring and resuming sessions across clients
- [Session Autonomy](docs/session-autonomy.md) — Unattended goals and session guardrails
- [Cross-Client Workflows](docs/cross-client-workflows.md) — Multi-step orchestration across agents
- [Self-Hosted Relay](relay/README.md) — Deploying your own remote relay for mobile access
- [Reproducible Build Checks](docs/frontend-runtime-build.md) — Dependency setup and native compile verification

---

## Contributing

Follow the [fork and pull request workflow](CONTRIBUTING.md). Issues and pull requests are welcome.

## License

Linger is released under the [MIT License](LICENSE). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for bundled third-party notices.
