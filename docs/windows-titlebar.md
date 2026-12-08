# Windows single-row titlebar

Windows uses the existing application toolbar as a 44px titlebar. Its single
logo, client selector, quota, status and settings share a row with minimize,
maximize/restore and close. Empty header space and the logo drag the window;
double-clicking them toggles maximize. Interactive controls never start a drag.
Windows retains its native resize border and system shadow.

`src-tauri/src/window_chrome.rs` configures both window creation paths. Windows
disables decorations and supplies a platform marker; macOS keeps its existing
AppKit overlay and traffic lights. Window permissions are restricted to the
Windows main-window label in `capabilities/windows-titlebar.json`.

`frontend/assets/linger-windows-chrome.{js,css}` supplies the Windows controls
outside Vue's tree so activation, main-view replacement and settings overlays
cannot remove or cover them. Before an application header exists, it supplies a
fallback drag/title area. Maximize state follows the real native window on
resize/focus, including system keyboard actions. Failed operations display a
short error message and remain retryable. Both mousedown and dblclick are
handled because WebView2's native move loop can consume mouse events; one
gesture must never maximize and immediately restore.

## Verification

From the project root:

```powershell
node tools/windows-titlebar-smoke.cjs
node tools/titlebar-mode-layout-smoke.cjs
node tools/viewport-guard-smoke.cjs
cargo check --locked --manifest-path src-tauri/Cargo.toml --bin linger
./tools/windows-titlebar-native-check.ps1
```

The Windows browser check covers seven clients, four widths, two themes,
single-logo geometry, hit testing, settings, keyboard controls, operation
failure/retry, activation/reload, and Mac non-interference. The existing Mac
check retains its 72 client/theme/width cases and quota/mode behavior.

The native check builds `examples/windows_chrome_check.rs` with isolated fixture
business responses. It does not initialize the real store, bridge, account
adapters or message transports. A separate app identifier isolates WebView data.
The example needs a Windows SDK manifest (`mt.exe`) to enable Common Controls v6;
the normal app already receives its manifest through Tauri's build hook.

The test connects to its own WebView with `defaultViewport: null`, never changes
native device metrics, and tests the real HWND: native title-strip geometry,
maximize/restore, OS pointer dragging, border resizing, double-click, minimize,
controls over settings and actual close. OS pointer input is allowed only when
the explicitly identified example window is visible and foreground. The test
always cleans up that example process, leaving the live Linger running.
Screenshots and the JSON result are written to `.linger-recon/windows-titlebar/`.

For a normal release use the project's existing Tauri build process. To stage a
standalone executable while the original `target/release/linger.exe` is running,
direct rustc output elsewhere:

```powershell
cd src-tauri
cargo rustc --release --locked --bin linger -- -o C:/path/to/linger-single-titlebar.exe
```

For a quicker local preview, the same command can use `-C opt-level=1 -C lto=thin
-C codegen-units=16` before `-o`. These flags apply only to that invocation;
the project's published release profile remains unchanged. Keep ThinLTO when
reusing this project's release dependency cache, which can contain LLVM bitcode.

The current process retains its embedded UI. Restart into the newly built
executable to see the integrated titlebar; reloading the old process cannot
replace its native window configuration.

On 2026-11-02, the full dev build (`cargo build --locked --bin linger`) and the
checks above passed. A local development preview was staged under
`release/windows-titlebar-preview-20261102/`. The release build encountered an
LLVM out-of-memory failure on this host; no new production installer was
generated. Quit the existing app before opening the preview because debug and
release processes can coexist while using the same account/session data.
