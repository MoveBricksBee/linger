#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: bash tools/package-macos-release.sh OUTPUT_DIRECTORY [TARGET] [--match-app INSTALLED_APP]

Build and verify a signed linger.app in a temporary Cargo target directory.
OUTPUT_DIRECTORY must be new and its parent must exist. The directory will
contain the verified app. TARGET defaults to the active Rust toolchain's host.
Use --match-app when preparing an update for an existing signed installation.
EOF
}

if [[ "${1:-}" == --help || "${1:-}" == -h ]]; then
  usage
  exit 0
fi

fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

[[ $# -ge 1 ]] || { usage >&2; exit 2; }
[[ "$(uname -s)" == Darwin ]] || fail "Run this command on macOS."
root="$(cd -- "$(dirname -- "$0")/.." && pwd -P)"
output_parent="$(cd -- "$(dirname -- "$1")" && pwd -P)"
output="$output_parent/$(basename -- "$1")"
shift
[[ ! -e "$output" && ! -L "$output" ]] || fail "Output already exists: $output"
case "$output_parent/" in
  "$root/frontend/"*) fail "Choose an output directory outside the bundled frontend." ;;
esac

target=
if [[ $# -gt 0 && "$1" != --match-app ]]; then
  target="$1"
  shift
fi
if [[ -z "$target" ]]; then
  target="$(rustc -vV | sed -n 's/^host: //p')"
fi
case "$target" in
  aarch64-apple-darwin|x86_64-apple-darwin) ;;
  *) fail "Unsupported macOS target: $target" ;;
esac

requirement=
if [[ $# -gt 0 ]]; then
  [[ $# -eq 2 && "$1" == --match-app && -d "$2" ]] || { usage >&2; exit 2; }
  installed="$(cd -- "$2" && pwd -P)"
  requirement="$(codesign -d -r- "$installed" 2>&1 | sed -n 's/^designated => //p')"
  [[ -n "$requirement" ]] || fail "Could not read the installed app's designated requirement."
fi

# Stage on the destination volume so publishing the verified bundle is a rename.
work_dir="$(mktemp -d "$output_parent/.linger-release.XXXXXXXX")"
created_output=false
cleanup() {
  status=$?
  if ! rm -r -- "$work_dir"; then
    printf 'Could not remove build directory: %s\n' "$work_dir" >&2
    [[ "$status" != 0 ]] || status=1
  fi
  if "$created_output" && [[ ! -d "$output/linger.app" ]]; then
    rmdir -- "$output" || true
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
printf 'Temporary release directory: %s\n' "$work_dir" >&2

export CARGO_TARGET_DIR="$work_dir/target"
export CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"
cd -- "$root/src-tauri"
cargo tauri build --bundles app --target "$target" -- --locked
bundle="$CARGO_TARGET_DIR/$target/release/bundle/macos/linger.app"
[[ -d "$bundle" && ! -L "$bundle" ]] || fail "Tauri did not produce the expected app: $bundle"
codesign --verify --deep --strict "$bundle"
if [[ -n "$requirement" ]]; then
  codesign --verify --deep --strict "-R=$requirement" "$bundle"
fi

mkdir -- "$output"
created_output=true
mv -- "$bundle" "$output/linger.app"
printf 'Verified release app: %s\n' "$output/linger.app"
