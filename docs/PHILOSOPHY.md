# slimvim: Design Philosophy and Architecture

`slimvim` is a local-first, scriptable editor structured around four strictly decoupled layers (`core`, `scripting`, `render`, and `system`).

## High-Level Decoupling Architecture

1. **`core`**
   A thin, mode-agnostic, local-first editing kernel (Rust/WASM). It owns buffer storage (rope), undo history, atomic transactions, selections, decorations/extmarks, and incremental syntax parsing. It contains zero UI, rendering, keybinding, or blocking I/O logic.

2. **`scripting`**
   A thick TypeScript layer implementing modes, keymaps, commands, and workflows over narrow, data-driven seams into `core`, `render`, and `system`. Keeping these seams data-driven lets an alternative runtime (such as Lua) bind to the same interfaces later without rewriting `core`. The plugin interface cleanly separates capabilities by layer:
   - **Buffer and state (`core`):** Atomic transactions, selections, extmarks/decorations, syntax queries, and buffer lifecycle events.
   - **View and input (`render`):** Input/keymap routing, viewport control, overlays and panels, custom view registration, and UI chrome hooks.
   - **Environment (`system`):** Async URI resource reads/writes/watches, listing collections, command and PTY execution, and host integrations (such as clipboard).

3. **`render`**
   Swappable input and presentation frontends bound to `core` and `scripting`, with multiple human and programmatic frontends supported over the same editing state. Examples include a WebGL2 canvas with text shaping for desktops and hardware keyboards, a native DOM text surface for touch-only phones preserving OS autocorrect and selection handles, future native views, and headless agent interfaces (such as an MCP server or CLI exposing `slimvim` state and operations to external agents, rather than running agents from inside `slimvim`).

4. **`system`**
   A general, asynchronous abstraction layer that can run locally or remotely. It abstracts two primitives:
   - **Editable resources:** A "file" is anything that can be edited, addressed via pluggable URL schemes (such as `file://`, `ssh://...`, `mem://...`).
   - **System execution:** Running shell commands, subprocesses, and PTY sessions across the target environment.

## Core Tenets

- **Local-First Editing (0 ms Truth):** All typing, selections, undo, and local view updates execute on the client. `system` I/O is strictly asynchronous and never sits in the keystroke loop. Unsaved local edits remain durable across flaky or offline links, and sync conflicts surface explicitly instead of silently overwriting work.
- **Modular Plugins Above `core`:** Built-in editing modes and workflows ship as toggleable TypeScript plugins using the exact same `core`, `render`, and `system` seams available to user scripts, with no privileged kernel backdoors and each module able to be enabled, disabled, or replaced independently.
- **Strict Layer Boundaries:** Buffer truth (`core`), presentation and input capture (`render`), behavior and workflows (`scripting`), and resource or process I/O (`system`) never bypass their declared data-driven interfaces.

## Anti-Patterns

- Thin-client remote UI streaming (round-tripping keystrokes to a remote editor process).
- Terminal-over-web rendering (`xterm.js` or VT100 escape streams) as the primary UI.
- Privileged built-in features that bypass the public plugin seams.

## Non-Goals

- Drop-in compatibility with host-coupled Neovim or Emacs plugins.

## Why Not Existing Editors?

- **Thin-client remote Neovim (`ext_multigrid` over WebSocket):** Unavoidable WAN RTT makes modal commands, scrolling, and plugin popups sluggish outside localhost. Speculative local echo only hides latency for basic typing and `h/j/k/l`.
- **Dual Neovim (local WASM shadow + remote Neovim):** Adds ~5.9 MB raw (~2.35 MB gzip), requires COOP/COEP headers for `SharedArrayBuffer`, hits ~27 ms WASI redraw latency and ~93 ms `safe_vgetc()` stalls on multi-key commands, and suffers split-brain rollbacks whenever remote plugins or keymaps diverge.
- **100% browser WASM Neovim + remote backend:** Loses unmodified Neovim configs anyway because WASM lacks LuaJIT `ffi` and dynamic `.so` loading, and host-coupled plugins (`telescope.nvim`, `oil.nvim`, `lazy.nvim`) fail over async remote I/O. It also retains a terminal-grid UI model that fights phone touch input.
- **Modding GNU Emacs or `wasmacs`:** Elisp and TRAMP solve pure scripting and remote resources cleanly, but GNU Emacs has no decoupled GUI protocol (`wasmacs` renders `emacs -nw` inside `xterm.js`). Supporting both a WebGL2 desktop canvas and a touch-native mobile surface requires writing a new C display backend inside Emacs itself, alongside Elisp and COOP/COEP constraints.
- **VS Code Web or standalone CodeMirror-vim:** Provide native DOM input and remote FS protocols, but couple tightly to DOM/CSS rendering and lack a thin, mode-agnostic Rust/WASM kernel paired with Emacs-level live hackability across both a GPU modal canvas and a mobile touch surface.
