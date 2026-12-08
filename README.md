# Linger

Linger is a local desktop inbox for the MCP tool `wait_for_user_input`. An agent posts a request, Linger shows it in its session, and the reply goes back to the waiting tool call. Linger saves the conversation on the computer.

## Download

Download **Linger Standalone** for Windows x64, Apple Silicon, or Intel Mac from [GitHub Releases](https://github.com/MoveBricksBee/linger/releases). The release also includes SHA-256 checksums. The current installers are unsigned.

## Run from source

Install Node.js 20 or later, Rust stable, Tauri CLI 2, and the [Tauri prerequisites for your platform](https://v2.tauri.app/start/prerequisites/).

```sh
cargo install tauri-cli --version 2.11.4 --locked
cd src-tauri
cargo tauri dev
```

Use `cargo tauri build` in the same directory to build an installer on the target operating system. The standalone profile is the default. The installer is named **Linger Standalone**. Its data lives in the `standalone` subdirectory of the `com.linger.app.standalone` app data directory.

## Connect an MCP client

1. Launch Linger. Open **MCP 配置** in the top right and copy the JSON to a client that supports stdio MCP servers.
2. Start a client session and call `wait_for_user_input` with a message. Keep the tool call open while it waits.
3. Select the session in Linger, enter a reply and click **发送回复**. **Ctrl+Enter** or **Command+Enter** also submits the reply.
4. Use the same MCP configuration after restarting Linger. The bridge port file stays at the path shown in the configuration.

The stdio bridge requires Node.js on the client's executable path. The desktop bridge listens on loopback. The first standalone release supports text requests and replies, a session list and a saved transcript. The public desktop does not install client patches.

## Development

Follow the [fork and pull request workflow](CONTRIBUTING.md). See [reproducible build checks](docs/frontend-runtime-build.md) for the dependency preparation and native compile checks.

## License

The Linger source is available under the [MIT License](LICENSE). See the [third-party notices](THIRD_PARTY_NOTICES.md) for bundled dependencies.
