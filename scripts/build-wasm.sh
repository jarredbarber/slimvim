#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

find_llvm_bin() {
    if [[ -n "${CC_wasm32_unknown_unknown:-}" ]]; then
        dirname "$CC_wasm32_unknown_unknown"
        return 0
    fi
    for candidate in \
        "/opt/homebrew/opt/llvm/bin" \
        "/usr/local/opt/llvm/bin" \
        "/usr/bin"
    do
        if [[ -x "$candidate/clang" ]] && "$candidate/clang" --target=wasm32-unknown-unknown -x c -c - -o /dev/null </dev/null 2>/dev/null; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

LLVM_BIN="$(find_llvm_bin)" || {
    echo "error: could not locate a clang toolchain supporting --target=wasm32-unknown-unknown." >&2
    echo "Install Homebrew LLVM (brew install llvm) or set CC_wasm32_unknown_unknown and AR_wasm32_unknown_unknown." >&2
    exit 1
}

export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-$LLVM_BIN/clang}"
export AR_wasm32_unknown_unknown="${AR_wasm32_unknown_unknown:-$LLVM_BIN/llvm-ar}"
export CFLAGS_wasm32_unknown_unknown="--sysroot=$ROOT_DIR/wasm-sysroot ${CFLAGS_wasm32_unknown_unknown:-}"

cd "$ROOT_DIR"
wasm-pack build crates/slimvim-wasm --release --target web --out-dir ../../web/src/wasm-pkg "$@"
