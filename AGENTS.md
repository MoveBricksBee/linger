# Linger development

Build and run the standalone desktop from `src-tauri/` with `cargo tauri dev`. See `README.md` for MCP setup and `CONTRIBUTING.md` for the fork and pull request workflow.

## Native WebView checks

- Connect Puppeteer to an existing desktop WebView with `defaultViewport: null`. Use a separate browser for phone and responsive fixtures.
- Run `node tools/viewport-guard-smoke.cjs` after changing desktop probes.

## Background tests

- Use synthetic input and an isolated app data directory for desktop and MCP tests.
- Start background child processes without a visible console on Windows and reap owned children on every exit path.
- Run the affected tests first. Check for an existing full regression before starting another one in the same checkout.
