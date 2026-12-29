#!/bin/sh
# Build the standalone dprint plugin. No WASI or host imports are needed.
set -eu
cd "$(dirname "$0")/.."
case ${1:-release} in
  debug) mode=--dev; output=${2:-target/debug/plugin.wasm} ;;
  release) mode=--release; output=${2:-target/plugin.wasm} ;;
  *) echo "usage: $0 [debug|release] [output]" >&2; exit 2 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
BLOOD_WASM_LD="$PWD/tools/wasm-ld" blood build jolt_plugin "$mode" \
  --target wasm32-unknown-unknown --emit cdylib -o "$work/jolt.wasm"
wasm-as plugin/state.wat -o "$work/state.wasm"
wasm-merge "$work/jolt.wasm" jolt "$work/state.wasm" env --all-features -o "$work/linked.wasm"
set -- --all-features '--remove-exports=jolt_state_*'
if [ "$mode" = --release ]; then set -- "$@" -O3; fi
wasm-opt "$@" "$work/linked.wasm" -o "$work/plugin.wasm"

# Test the exact bytes we publish, including the host protocol and the
# effect of a per-project setting.
printf 'class Smoke{int x;}\n' >"$work/Smoke.java"
printf '{"plugins":["./plugin.wasm"],"jolt":{"indentWidth":3}}\n' >"$work/dprint.json"
dprint=$(command -v dprint)
(cd "$work" && "$dprint" fmt Smoke.java >/dev/null)
printf 'class Smoke {\n   int x;\n}\n' | cmp - "$work/Smoke.java"
mkdir -p "$(dirname "$output")"
cp "$work/plugin.wasm" "$output"
