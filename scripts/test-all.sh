#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "=== 0. Verifying gitignored deploy files and browser-free render invariants ==="
if [[ -n "$(git ls-files '.agents/skills/deploy-*')" ]]; then
  echo "error: .agents/skills/deploy-* files must remain untracked" >&2
  exit 1
fi

if cargo tree -p slimvim-render | grep -E 'wasm-bindgen|web-sys|js-sys' >/dev/null; then
  echo "error: slimvim-render must not depend on wasm-bindgen, web-sys, or js-sys" >&2
  exit 1
fi

if grep -rn 'include_bytes!' crates/slimvim-render/src crates/slimvim-wasm/src >/dev/null 2>&1; then
  echo "error: include_bytes! must not be used in slimvim-render or slimvim-wasm" >&2
  exit 1
fi

echo "=== 1. Building WASM package and running Node WASM verification ==="
./scripts/build-wasm.sh
node --test tests/wasm/verify_wasm.mjs

echo "=== 2. Running clippy, workspace tests, and building slimvim-daemon + slimvim-macos ==="
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p slimvim-macos --test tracer_bullet
cargo build -p slimvim-daemon
cargo build -p slimvim-macos --bin slimvim

echo "=== 3. Typechecking, building web/, and running Playwright E2E ==="
cd "$ROOT_DIR/web"
needs_npm_ci() {
  [[ ! -d "$ROOT_DIR/web/node_modules" ]] && return 0
  [[ ! -x "$ROOT_DIR/web/node_modules/.bin/tsc" ]] && return 0
  [[ ! -f "$ROOT_DIR/web/node_modules/.package-lock.json" ]] && return 0
  node -e '
    const fs = require("node:fs");
    const lock = JSON.parse(fs.readFileSync("package-lock.json", "utf8"));
    const inst = JSON.parse(fs.readFileSync("node_modules/.package-lock.json", "utf8"));
    if (lock.lockfileVersion !== inst.lockfileVersion) process.exit(1);
    const lp = lock.packages || {};
    const ip = inst.packages || {};
    for (const [k, v] of Object.entries(lp)) {
      if (k === "" || v.optional) continue;
      const iv = ip[k];
      if (!iv || iv.version !== v.version || iv.integrity !== v.integrity) process.exit(1);
    }
    for (const [k, iv] of Object.entries(ip)) {
      const v = lp[k];
      if (!v || iv.version !== v.version || iv.integrity !== v.integrity) process.exit(1);
    }
  ' 2>/dev/null || return 0
  return 1
}

if needs_npm_ci; then
  echo "=== Bootstrapping web dependencies (npm ci) ==="
  npm ci
fi

npm run typecheck
npm run build

echo "=== 3b. Verifying WASM/web payload size budgets ==="
node "$ROOT_DIR/scripts/check-budgets.mjs"
node --test "$ROOT_DIR/tests/budgets/verify_budgets.mjs"

npx playwright test

cd "$ROOT_DIR"
if [[ -x "$ROOT_DIR/.agents/skills/deploy-gigahector/scripts/test-deploy.sh" ]]; then
  echo "=== 4. Running deploy script mock tests ==="
  "$ROOT_DIR/.agents/skills/deploy-gigahector/scripts/test-deploy.sh"
fi

echo "=== All test seams passed ==="
