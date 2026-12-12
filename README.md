<p align="center">
  <img src="frontend/assets/linger-icon.png" alt="Linger" width="76" height="76" />
</p>

<h1 align="center">Linger</h1>

<p align="center">
  <strong>The open-source local inbox for AI coding agents.</strong><br/>
  Turns any MCP-capable coding agent (Cursor, Claude Code, ChatGPT, Antigravity, Kiro, Grok) into a persistent, interactive conversation you can reply to from desktop or mobile — and hand off across clients without losing context.
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">Website</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">Download</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#getting-started">Getting started</a> ·
  <a href="docs/session-handoff.md">Cross-Client Handoff</a>
</p>

---

You and your agents stay in the same conversation, live and uninterrupted. When an agent pauses for input, its message lands in Linger immediately; when you reply from your desk or your phone, the waiting tool call resumes right where it left off.

No cloud lock-in. Every transcript, session state, and handoff archive stays on your machine.

---

## How it works

Linger connects to coding agents through a single, standard MCP tool — `wait_for_user_input`:

```json
{
  "tool": "wait_for_user_input",
  "arguments": {
    "message": "Finished the refactor and all 52 tests pass. Ready to deploy?",
    "followups": ["Deploy to staging", "Review the diff first"]
  }
}
```

- **Local loopback bridge**: A lightweight Node.js stdio bridge forwards `wait_for_user_input` calls over `127.0.0.1` to the native Rust + Tauri desktop app. Restarting Linger keeps your MCP config intact.
- **Plain, durable local state**: Conversations, pending waits, and handoff records live locally in SQLite and Markdown archives on your computer.
- **Cross-client session handoff**: Move an active conversation from one client to another (for example, ChatGPT → Antigravity, Cursor → Claude Code, or Kiro → Cursor). Linger reads and redacts the native transcript, archives it locally, and delivers it by file reference or chunked inline prompt depending on what the target client can access. See [docs/session-handoff.md](docs/session-handoff.md).
- **Reply from anywhere**: Open the mobile web companion on your local Wi-Fi, or connect through your own self-hosted relay ([relay/README.md](relay/README.md)) with end-to-end encryption.
- **Your workflow stays yours**: Configure session autonomy, auto-replies, and cross-client workflows locally without modifying or patching your editors.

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
3. Start a session and let the agent call `wait_for_user_input`. Select the session in Linger and press `Cmd+Enter` (macOS) or `Ctrl+Enter` (Windows/Linux) to reply.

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
