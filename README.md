<div align="center">

<img src="frontend/assets/linger-icon.png" alt="Linger" width="88" height="88" />

# Linger

**A local-first desktop & mobile inbox for AI coding agents via MCP.**

Keep long-running agent sessions interactive, transfer context across clients, and reply from your desktop or phone — without losing state or handing your conversations to a third-party cloud.

[![Website](https://img.shields.io/badge/Website-linger.thinkerly.cn-111827?logo=google-chrome&logoColor=white)](https://linger.thinkerly.cn/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Built with Tauri 2](https://img.shields.io/badge/Tauri-2.x-24C8DB?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Rust](https://img.shields.io/badge/Rust-stable-000000?logo=rust)](https://www.rust-lang.org/)
[![Node.js](https://img.shields.io/badge/Node.js-20%2B-339933?logo=node.js&logoColor=white)](https://nodejs.org/)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

[Website](https://linger.thinkerly.cn/) · [Features](#features) · [Architecture](#architecture) · [Quick Start](#quick-start) · [Connect an MCP Client](#connect-an-mcp-client) · [Documentation](#documentation) · [Contributing](#contributing)

</div>

---

## Overview

Modern AI coding agents (Cursor, Claude Code, ChatGPT, Antigravity, Kiro, Grok, and other MCP-compatible hosts) frequently pause for clarification, approvals, or follow-up instructions. **Linger** bridges those waiting turns into a single local desktop app and optional mobile companion:

1. An agent calls the MCP tool `wait_for_user_input` with its reply or question.
2. Linger receives the request over a local loopback bridge, persists the transcript on your machine, and surfaces it in a unified inbox.
3. You reply from the desktop app (or from your phone over LAN / self-hosted relay), and your response flows straight back into the waiting agent turn.

---

## Features

- **Local-First MCP Inbox** — Loopback stdio-to-TCP bridge (`wait_for_user_input`) with persistent local transcripts, session management, and zero mandatory cloud dependency.
- **Cross-Client Session Handoff** — Transfer and resume active conversations across different AI clients (Cursor, ChatGPT, Claude Code, Antigravity, Kiro, Grok CLI, Grok Bot) with automatic transcript cleaning, redaction, file-or-inline delivery, and durable recovery. See [docs/session-handoff.md](docs/session-handoff.md).
- **Mobile Companion & Self-Hosted Relay** — Continue reviewing and replying to agent sessions from your phone over local Wi-Fi or your own self-hosted relay server (`relay/`).
- **Session Autonomy & Workflows** — Configure unattended goals, auto-replies, and cross-client workflows while keeping execution auditable on your machine. See [docs/session-autonomy.md](docs/session-autonomy.md) and [docs/cross-client-workflows.md](docs/cross-client-workflows.md).
- **Native Desktop Performance** — Built with Rust + Tauri 2 for macOS and Windows with low memory overhead and standalone data isolation.

---

## Architecture

```mermaid
flowchart LR
    A["MCP Clients / Agents<br/>(Cursor, Claude Code, Antigravity, Kiro, ...)"] -->|stdio MCP<br/>wait_for_user_input| B["Linger Stdio Bridge<br/>(Node.js)"]
    B -->|Loopback TCP| C["Linger Desktop<br/>(Rust + Tauri 2)"]
    C <--> D["Local Storage<br/>(SQLite & Transcripts)"]
    C <-->|LAN HTTP / SSE| E["Mobile Web Companion"]
    C <-->|Optional E2EE| F["Self-Hosted Relay<br/>(relay/)"]
    F <--> E
```

---

## Quick Start

> **Prebuilt Installers:** Download desktop installers directly from the official website at [linger.thinkerly.cn](https://linger.thinkerly.cn/).

### Prerequisites

- **Node.js** 20 or later
- **Rust** stable toolchain
- **Tauri CLI 2** (`2.11.4`) and the [Tauri platform prerequisites](https://v2.tauri.app/start/prerequisites/)

### Run from Source

```sh
cargo install tauri-cli --version 2.11.4 --locked
cd src-tauri
cargo tauri dev
```

### Build a Standalone Installer

```sh
cd src-tauri
cargo tauri build
```

- The standalone profile is the default and produces **Linger Standalone**.
- Local data is stored in the `standalone` subdirectory of the `com.linger.app.standalone` application data directory.
- The public standalone build does **not** install client patches.

---

## Connect an MCP Client

1. Launch **Linger**, open **MCP 配置** in the top-right corner, and copy the generated JSON configuration into any client that supports stdio MCP servers.
2. Start a session in your client and invoke `wait_for_user_input` with a message, keeping the tool call open while waiting.
3. Select the session in Linger, type your response, and submit with **发送回复** (`Ctrl+Enter` on Windows/Linux, `Cmd+Enter` on macOS).
4. After restarting Linger, your existing MCP configuration continues to work — the bridge port file remains at the same path.

> **Note:** The stdio bridge requires `node` on the MCP client's `PATH`, and the desktop bridge listens strictly on loopback (`127.0.0.1`).

---

## Project Structure

```text
linger/
├── src-tauri/           # Rust backend, Tauri app, MCP bridge, mobile server, handoff engine
├── frontend/            # Standalone desktop UI and shared web assets
├── relay/               # Optional self-hosted relay server and phone web shell bundler
├── docs/                # Architecture specs, build guides, and feature documentation
├── tools/               # Smoke tests, build helpers, and verification scripts
└── scripts/             # Packaging and environment scripts
```

---

## Documentation

| Document | Description |
| --- | --- |
| [Frontend & Native Build Checks](docs/frontend-runtime-build.md) | Reproducible dependency setup and native compile checks |
| [Cross-Client Session Handoff](docs/session-handoff.md) | Transferring and resuming conversations across clients |
| [Session Autonomy](docs/session-autonomy.md) | Unattended goals, guardrails, and session-level automation |
| [Cross-Client Workflows](docs/cross-client-workflows.md) | Multi-step workflow orchestration across agents |
| [Self-Hosted Relay Guide](relay/README.md) | Deploying your own remote relay for mobile access |
| [Contributing Guide](CONTRIBUTING.md) | Fork-and-PR workflow and development guidelines |

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) for the fork-and-PR workflow, coding standards, and required CI checks before opening a pull request.

---

## License

Linger is open-source software licensed under the [MIT License](LICENSE).
See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for bundled third-party dependency notices.
