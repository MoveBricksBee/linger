#!/usr/bin/env bash
# Native Mac build/shared-code checks. Does not launch, install or replace the app.
set -euo pipefail
if [[ "$(uname -s)" != "Darwin" ]]; then
  printf '%s\n' 'Run this script on macOS with Xcode command-line tools, Rust and Node >= 22.12.' >&2
  exit 2
fi
task_root="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
cd -- "$task_root"
command -v cargo >/dev/null
command -v node >/dev/null
xcrun --find clang >/dev/null
node -e 'const [a,b]=process.versions.node.split(".").map(Number); if(a<22 || (a===22 && b<12)) { console.error("Node >=22.12 required"); process.exit(1); }'
case "$(uname -m)" in
  arm64) task_macos_minimum='11.0' ;;
  *) task_macos_minimum='10.15' ;;
esac
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-$task_macos_minimum}"
node tools/naming-compat-smoke.cjs
node tools/naming-runtime-purity-smoke.cjs
node tools/panel-smoke.cjs
cargo check --locked --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml commands::
cargo test --locked --manifest-path src-tauri/Cargo.toml autochat::
cargo test --locked --manifest-path src-tauri/Cargo.toml migrate::
cargo build --locked --manifest-path src-tauri/Cargo.toml
printf '%s\n' 'Native Mac build/shared-code checks passed.'
printf '%s\n' 'Native app/WebKit, Cmd shortcuts, TIFF clipboard, local-file opening, notifications and phone connectivity still need an interactive Mac acceptance run.'
