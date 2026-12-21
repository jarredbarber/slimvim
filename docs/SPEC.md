# slimvim v1 Web MVP & macOS Tracer Bullet Specification

Aligned with [PHILOSOPHY.md](PHILOSOPHY.md) and [ARCHITECTURE.md](ARCHITECTURE.md).

## 1. Deliverables

1. **Web MVP (`web/` + `slimvim-wasm` + `slimvim-daemon`):**
   - Local-first synchronous Rust/WASM editor with `WebGL2View` (desktop and hardware keyboard) and `DomTouchView` (touch phones with post-mutation DOM-to-rope diffing and `historyUndo`/`historyRedo` interception).
   - Compiled modular Rust plugins behind `Plugin` and `PluginContext`: `mode_vim` (default Vim modal grammar), `mode_touch` (modeless semantic intents), `picker` (fuzzy file and buffer picker), `lsp_client`, `clipboard`, and `conflict`.
   - Statically linked Tree-sitter plus 7 grammars (`markdown`, `rust`, `typescript`/`javascript`, `lua`, `python`, `json`/`toml`, `bash`) with step-limited parse cancellation and viewport-bounded highlight queries (validated first in Spike 0).
   - Dedicated OPFS WAL Worker (`base_revision` snapshot on first dirty edit plus continuous transactions plus `pagehide` best-effort flush plus `navigator.locks` single-owner lock with read-only / Take Over UI on second tab) and atomic `write_cas` conflict resolution on `slimvim-daemon`.
   - External font loading through the TypeScript shell (no large embedded fonts inside WASM) and CI regression gates locked from Spike 0 baselines.
   - Gitignored `.agents/skills/deploy-gigahector/` script deploying `slimvim` to `slimvim.jbarb.io` on port `8086` (preserving `webnvim` on `8085`).
2. **Native macOS Tracer Bullet (`crates/slimvim-macos`):**
   - `winit` + `wgpu` (Metal) native macOS window rendering the exact same `slimvim-render` flat GPU instance buffers (`bg`, `glyph`, `primitive`, `overlay`) as `WebGL2View`.
   - Supports both in-process `LocalSystem` (direct local disk, `rg`, local LSP, no daemon required) and `--remote ws://...` connecting to `slimvim-daemon`.

## 2. Workspace Crate Boundaries

All core crates stay free of browser and WASM dependencies so both `slimvim-wasm` and `slimvim-macos` link the exact same engine:

- `crates/slimvim-protocol`: Wire envelopes, URI types (`file://`, `mem://`), `BaseRevision` (`byte_len`, `sha256`), `FileMetadata`, `WatchEvent`, `SearchMatch`, `LspStream*`, `ConfigFile`, `ThemeTokens`.
- `crates/slimvim-core`: `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]`. `Buffer` (`ropey`, monotonic `BufferRevision`, `base_revision`, `UndoTree`, anchored `Decoration`s, bounded `(BufferRevision, EditDelta)` ring buffer, UTF-16/UTF-8 mapping helpers, `SyntaxEngine`), `ViewState` (per-view selections, viewport, folds, viewport-bounded soft-wrap), `Workspace` (split tree, open buffers, focus), `EditIntent`, `Transaction`.
- `crates/slimvim-plugins`: `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]`. `Plugin` trait, `PluginContext`, `HostBootstrap` (registry, declarative config, multi-key chord and pending-operator keymap resolver, focus routing), and toggleable compiled plugins (`mode_vim`, `mode_touch`, `picker`, `lsp_client`, `clipboard`, `conflict`).
- `crates/slimvim-render`: Browser-free text shaper (`rustybuzz` + `swash`), `GlyphAtlas` (populated from runtime font bytes), procedural box/underline primitives, and flat GPU instance buffer packing (`RenderFrame`) consumed by both WebGL2 and `wgpu`.
- `crates/slimvim-wasm`: Thin `wasm-bindgen` `cdylib` exposing `SlimVimEditor`, fresh-per-draw buffer pointers, DOM touch reconciliation hooks, and WAL snapshot/transaction codecs.
- `crates/slimvim-daemon`: Axum + Tokio host daemon (`path_guard`, `file://` CRUD, atomic `write_cas`, `mtime` hash-skip cache, binary and size caps, `notify` watcher, streaming `rg` search, cancelable `exec`, LSP stdio streams, config endpoint, static `web/dist` serving, WebSocket `Origin` guard, default bind `127.0.0.1:8086`).
- `crates/slimvim-macos`: Native macOS `winit` + `wgpu` Metal app plus in-process `LocalSystem` and remote WebSocket `SystemClient`.

## 3. Core Functional Requirements

- **Vim modal grammar (`mode_vim`):** Normal, Insert, Visual, VisualLine, Command (`:w`, `:q`, `:wq`, `:e <path>`, `:sp`, `:vsp`, `:bn`, `:bp`), Search (`/`, `?`, `n`, `N`), motions (`h/j/k/l`, `w/b/e`, `0/$/^`, `gg/G`, `f/F/t/T`, `<C-d>/<C-u>`), operators (`d`, `c`, `y`) with motions and text objects (`iw/aw`, `i"/a"`, `i'/a'`, `i(/a(`, `i{/a{`, `i[/a[`), `x`, `p/P`, `i/I/a/A/o/O`, `u`/`<C-r>`, counts, and registers.
- **Touch mode (`mode_touch` + `DomTouchView`):** Post-mutation `MutationObserver` DOM-to-rope diffing with UTF-16/UTF-8 conversion, composition batching, pinned active-selection rows, and cancelable `beforeinput` interception for `historyUndo`/`historyRedo`.
- **Durability and conflicts:** WAL base snapshot on first dirty edit plus continuous worker writes; `navigator.locks` single-owner per session with read-only and Take Over UI on second tab; atomic `write_cas` conflict metadata with explicit diff/keep/adopt/save-as UI; `watch` auto-reloads clean buffers and flags dirty buffers.
- **File limits:** Reject non-UTF-8 binary files cleanly; cap editable text file size (default 4 MB full syntax / 16 MB max editable in v1).
- **LSP:** Daemon stdio bridge plus `lsp_client` plugin negotiating `positionEncoding: "utf-8"` (UTF-16 fallback), forwarding diagnostics as anchored decorations, hover, completion, and go-to-definition, mapping or discarding stale results via the `BufferRevision` delta ring.
- **Verification:** `./scripts/test-all.sh` runs Rust workspace unit/integration tests, clippy (`-D warnings`), WASM build, TypeScript typecheck/build, Playwright E2E (`WebGL2View`, `DomTouchView`, WAL recovery, conflicts, LSP), budget gates, and `slimvim-macos` headless offscreen render verification.
