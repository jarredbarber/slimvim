# slimvim

Local-first code editor built on a synchronous Rust engine, compiled to WebAssembly for desktop and mobile browsers and to a native `wgpu` Metal frontend on macOS, paired with an asynchronous host daemon (`slimvim-daemon`).

## Screenshots

### Desktop (`WebGL2View`)

![slimvim Desktop WebGL2View](docs/screenshots/desktop-webgl2.png)

### Mobile (`DomTouchView`)

<img src="docs/screenshots/mobile-touch.png" alt="slimvim Mobile DomTouchView" width="320" />

### Native macOS (`wgpu` Metal)

![slimvim Native macOS Metal](docs/screenshots/macos-metal.png)

## Architecture & Features

- **Core (`crates/slimvim-core`, `crates/slimvim-syntax`)**: Rope-backed UTF-8 buffers, atomic `Transaction` mutations, full undo tree, forward `(BufferRevision, EditDelta)` position mapping, per-view splits/soft-wrap (`ViewState`), and statically linked Tree-sitter highlighting across 7 grammar families (`markdown`, `rust`, `typescript`/`tsx`/`javascript`, `lua`, `python`, `json`/`toml`, `bash`).
- **Compiled Plugins (`crates/slimvim-plugins`)**: Modular `Plugin` trait behind `PluginContext` and `HostBootstrap`: `mode_vim` (Normal/Insert/Visual/Command/Search), `mode_touch` (semantic intents), `picker` (fuzzy file and buffer picker), `file_browser` (directory browser with create/rename/delete/splits via `<Space>e` / `:Ex`), `settings` (live UI, colorscheme, and plugin panel persisted to `.slimvim.toml` via `<Space>,` / `:Settings`), `lsp_client`, `clipboard`, and `conflict`.
- **Shared GPU Renderer (`crates/slimvim-render`)**: Browser-free `rustybuzz` + `swash` glyph atlas supporting Regular, Bold, and Italic font faces and flat GPU instance buffers (`bg`, `glyph`, `primitive`, `overlay`) consumed identically by the WebGL2 and `wgpu` Metal translucent floating compositors (`backdropBlur`, `floatingOpacity`).
- **Web Views & Durability (`crates/slimvim-wasm`, `web/`)**:
  - `WebGL2View` for desktop and hardware-keyboard devices, with layered floating compositor (`backdropBlur`, `floatingOpacity`).
  - `DomTouchView` for touch phones (`contenteditable` with post-mutation DOM-to-rope diffing, pinned selection rows, touch-friendly File Browser and Settings overlays, and `historyUndo`/`historyRedo` interception).
  - Local OPFS / IndexedDB WAL with `navigator.locks` single-tab session ownership and explicit `write_cas` conflict resolution.
- **Host Daemon (`crates/slimvim-system`, `crates/slimvim-daemon`)**: Axum + Tokio server providing workspace-contained `file://` I/O, compare-and-swap writes, `notify` file watching, streaming `ripgrep` search, cancelable `exec`, LSP stdio bridges, and `slimvim-daemon import-theme` for importing Neovim colorschemes.
- **Native macOS (`crates/slimvim-macos`)**: `winit` + `wgpu` Metal app running against in-process `LocalSystem` or `--remote ws://...`.

See [`docs/PHILOSOPHY.md`](docs/PHILOSOPHY.md), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), and [`docs/SPEC.md`](docs/SPEC.md) for design details.

## Getting Started

Prerequisites: Rust 1.90+, `wasm-pack`, LLVM/clang with `wasm32-unknown-unknown` support (for example `brew install llvm` on macOS), Node.js 20+, and `ripgrep` (`rg`) for workspace search.

### Web UI + `slimvim-daemon`

```bash
# 1. Build the WASM package and web bundle
./scripts/build-wasm.sh
cd web && npm ci && npm run build && cd ..

# 2. Start the daemon serving the workspace and web UI on http://127.0.0.1:8086
cargo run -p slimvim-daemon -- --workspace /path/to/project --static-dir web/dist
```

For Vite hot-reload development (`http://127.0.0.1:5173` proxying `/ws` and `/health` to `:8086`):

```bash
cargo run -p slimvim-daemon -- --workspace /path/to/project
cd web && npm run dev
```

### Native macOS (`slimvim`)

```bash
# Open a local file or workspace directly (no daemon required)
cargo run -p slimvim-macos --bin slimvim -- path/to/file.rs

# Or connect to a running slimvim-daemon
cargo run -p slimvim-macos --bin slimvim -- --remote ws://127.0.0.1:8086/ws path/to/file.rs
```

### Configuration & Security

- Configuration (`crates/slimvim-config`, `crates/slimvim-protocol`) uses declarative TOML or JSON (`ConfigFile`) for `enabled_plugins`, `disabled_plugins`, `plugin_settings`, `keymaps`, and semantic `theme` (`ThemeTokens`), with 12 built-in colorschemes switchable at runtime via `:colorscheme <name>` or `<Space>,`, Neovim theme import via `slimvim-daemon import-theme <name>`, and shared rendering across `WebGL2View`, `DomTouchView`, and `slimvim-macos`.
- `slimvim-daemon` binds to `127.0.0.1:8086` by default and validates WebSocket `Origin` headers (`--origin` / `SLIMVIM_ORIGINS`). Authentication is intentionally left to the reverse-proxy or tunnel layer (such as Cloudflare Access or Caddy).

## Verification

Run the full verification suite (clippy, Rust workspace tests, WASM checks, TypeScript typecheck/build, Playwright E2E, and headless `wgpu` Metal render check):

```bash
./scripts/test-all.sh
```
