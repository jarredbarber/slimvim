# slimvim Performance & Payload Budgets

Per [PHILOSOPHY.md](PHILOSOPHY.md) Tenet 8 (*Latency and size budgets beat feature creep*), `slimvim` locks payload size and synchronous CPU latency budgets in [`docs/budgets.json`](budgets.json) and enforces them in `./scripts/test-all.sh` and GitHub Actions CI.

## 1. Payload Size Baselines & Ceilings

Measured from commit `aae8e28` (built with `./scripts/build-wasm.sh` and `npm run build` in `web/`, after #95 Vim parity, colorschemes, file browser, compositor, and settings landed). Deterministic compression sizes use `gzip -9 -n` (`zlib.gzipSync(..., { level: 9 })`).

| Artifact / Bundle | Baseline Raw (B) | Baseline `gzip -9` (B) | CI Raw Ceiling (B) | CI `gzip -9` Ceiling (B) |
| --- | ---: | ---: | ---: | ---: |
| `web/src/wasm-pkg/slimvim_wasm_bg.wasm` | 11,709,986 | 2,331,866 | 12,700,000 | 2,520,000 |
| External-font-free `web/dist/` (excludes `web/dist/fonts/**`) | 11,892,942 | 2,405,989 | 12,900,000 | 2,600,000 |

Notes on `aae8e28` measurements:
- External-font-free `web/dist/` comprises 10 files (`index.html`, `manifest.webmanifest`, `icons/*`, `assets/index-*.js`, `assets/walWorker-*.js`, and `assets/slimvim_wasm_bg-*.wasm`), recalibrated from the earlier `b19c6b2` MVP baseline (11,118,276 B WASM raw / 2,113,094 B `gzip -9`; 11,270,079 B `web/dist/` raw / 2,181,109 B `gzip -9`).
- External fonts stay separate in `web/dist/fonts/` (`JetBrainsMono-Regular.ttf`: 270,224 B raw / 127,650 B `gzip -9`; `JetBrainsMono-Bold.ttf`: 274,096 B raw / 129,931 B `gzip -9`; `JetBrainsMono-Italic.ttf`: 276,084 B raw / 133,525 B `gzip -9`; `SymbolsNerdFontMono-Regular.ttf`: 2,610,012 B raw / 1,611,853 B `gzip -9`) and are never embedded inside WASM or JS bundles.
- Ceilings provide ~8–8.5% headroom over the local macOS LLVM baseline to absorb minor `rustc` / Linux `clang` codegen differences while still failing immediately on accidental font embedding (`include_bytes!`) or large dependency growth.

## 2. Playwright Headless SwiftShader CPU Baselines & Ceilings

Measured in Chromium headless with `--use-gl=angle --use-angle=swiftshader --enable-unsafe-swiftshader` on a 2,000-line syntax-highlighted Rust buffer (`bench.rs`) served by a live `slimvim-daemon`, after 10 warm-up iterations and `N = 60` measured iterations (`nearest-rank` percentiles, `performance.now()` quantized at 0.1 ms).

| Metric | Scope | Local Baseline p50 (ms) | Local Baseline p95 (ms) | CI p50 Ceiling (ms) | CI p95 Ceiling (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| Keystroke-to-commit | `keydown` -> `SlimVimEditor::apply_key_chord` + `flushPostDispatch` + `scheduleRender` | 3.0 | 3.4 | 12.0 | 20.0 |
| `RenderFrame` prepare | `SlimVimEditor::rebuild_frame` + `WebGL2View::prepareFrameViews` (`Float32Array` view prep) | 0.9 | 1.1 | 5.0 | 10.0 |

Local Apple Silicon runs on `aae8e28` measured keystroke-to-commit at 3.0 ms p50 / 3.4 ms p95, and `RenderFrame` prepare at 0.9 ms p50 / 1.1 ms p95. CI ceilings include calibrated headroom (~4–6x on p50, ~6–12x on p95) for shared `ubuntu-latest` VM runners while still catching O(file-size) syntax or layout regressions and blocking async/network I/O in the edit loop.

## 3. Enforcement & Commands

- **Payload size gate:** `node scripts/check-budgets.mjs` (plus negative/lowered-ceiling unit tests in `node --test tests/budgets/verify_budgets.mjs`). Verifies WASM raw/gzip bytes, external-font-free `web/dist/` raw/gzip bytes, font separation outside `web/dist/fonts/`, and `docs/BUDGETS.md` ceiling sync against `docs/budgets.json`.
- **SwiftShader latency gate:** `npx playwright test tests/budgets.spec.ts` (inside `web/`). Logs min/p50/p95/max timings to stdout, writes `budget-report.json` to Playwright test-results on breach (uploaded by CI on failure), and asserts zero GL, console, or page errors.
- **CI integration:** `./scripts/test-all.sh` runs both gates automatically on every push/PR to `main` via `.github/workflows/ci.yml`.
