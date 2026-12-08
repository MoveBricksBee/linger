# Reproducible frontend runtime

The desktop uses Tauri v2 and serves the HTML, CSS and JavaScript source in `frontend/`. The build also prepares shared editor resources locally from the official `monaco-editor` npm package (0.55.1), bundled with esbuild 0.25.12. Package versions, transitive dependencies and registry integrity hashes are committed in `tools/frontend-runtime/package-lock.json`.

## Fresh checkout

Install Node.js 20+ with npm, Rust stable, Tauri CLI 2 and the [native platform prerequisites](https://v2.tauri.app/start/prerequisites/). For an Intel Mac, install Xcode Command Line Tools and use the native Rust toolchain. From the project root:

```sh
node tools/prepare-frontend.cjs
cd src-tauri
cargo tauri dev --features standalone --target x86_64-apple-darwin
```

`cargo tauri build --features standalone --target x86_64-apple-darwin` builds the Intel Mac application bundle. Windows, Linux and Apple Silicon use `cargo tauri dev --features standalone` / `cargo tauri build --features standalone` on their respective operating systems. For plain `cargo check`, `cargo run` and `cargo build`, the same preparation is invoked by `src-tauri/build.rs`. There is no root npm application manifest and no Electron rebuild step in the current desktop.

The explicit preparation command is optional: Cargo automatically runs it before embedding frontend files. The first run uses `npm ci` in `tools/frontend-runtime/`; it needs access to `https://registry.npmjs.org/`. Later runs validate the input and output SHA-256 hashes and need neither npm nor network access while the generated assets are current. Node must remain on PATH. After an input changes, the script rebuilds with already installed dependencies; if the lockfile changes or dependencies are absent, it runs `npm ci` again. A completely new offline checkout needs a populated npm package cache or an initial online preparation.

## What to commit

Commit the source recipe (`tools/prepare-frontend.cjs`, `tools/frontend-runtime/` excluding `node_modules`), its smoke tests, the Cargo hook, ignore rules, documentation and CI workflow. Generated JavaScript, CSS, the output hash manifest and license copies remain ignored.

The source recipe generates the editor modules, worker bundles, a stylesheet and Monaco's license text and notices. Some generated filenames provide stable paths for existing consumers. Editor integrations can use Monaco's public API.

Worker routing and bundling follow Monaco's [ESM integration guidance](https://github.com/microsoft/monaco-editor/blob/main/docs/integrate-esm.md) and [esbuild sample](https://github.com/microsoft/monaco-editor/blob/main/samples/browser-esm-esbuild/build.js). Editor, JSON, CSS, HTML and TypeScript workers are bundled locally, with no runtime CDN dependency. CSS includes the editor font as a data URL. The build stages all output before copying it into `frontend/assets/`, and writes the output hash manifest last so an incomplete build is repaired on the next run.

## Verification and repair

From the project root:

```sh
# Check completeness and content hashes without installing or changing anything.
node tools/prepare-frontend.cjs --check

# Regenerate outputs even if their current hashes match.
node tools/prepare-frontend.cjs --force

# Source-only fixture: no existing assets, node_modules or build output copied.
node tools/frontend-runtime-smoke.cjs

# With the existing browser-probe environment, exercise all five real workers.
node tools/frontend-runtime-browser-smoke.cjs

# Native Rust compilation (preparation runs automatically).
cargo check --locked --features standalone --manifest-path src-tauri/Cargo.toml
```

The smoke test covers an empty checkout's first preparation, dependency lockfile installation, repeat builds, offline cache reuse, byte-identical regeneration, missing/corrupt worker recovery and source-input invalidation. CI runs this test on Windows, macOS and Linux. CI's frontend job does not claim to build or launch the native desktop.

The browser smoke exercises real TypeScript/JSON diagnostics, CSS color extraction, HTML document symbols, editor diff computation and stylesheet loading, and checks that all five workers load without resource errors or worker fallback. By default it uses the existing Windows probe's Puppeteer installation; on another machine set `LINGER_PUPPETEER_MODULE` to an installed `puppeteer-core` module path and `LINGER_BROWSER_EXECUTABLE` to Chrome/Chromium.

When upgrading Monaco/esbuild, edit the scoped package manifest, regenerate its lockfile with npm, prepare again and rerun both the source-only smoke and browser/editor regression. Do not just rename arbitrary downloaded JavaScript to the compatibility filenames.
