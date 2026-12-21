# slimvim Architecture

This document maps the tenets in [PHILOSOPHY.md](PHILOSOPHY.md) onto subsystems, data flows, and v1 scope.

## 1. Topology

`slimvim` has two halves joined by one asynchronous protocol:

```text
+--------------------------------------------------------------+
|                  editor (browser, Rust/WASM)                 |
|                                                              |
|  core: Buffers, Transactions, Undo, Syntax, Layout           |
|  plugins: Modes, Picker, LSP client, Clipboard, ...          |
|  views: WebGL2View | DomTouchView                            |
|  persistence: local WAL                                      |
+-------------------------------+------------------------------+
                                | WebSocket (system protocol)
+-------------------------------v------------------------------+
|                system (slimvim-daemon on host)               |
|                                                              |
|  Resources (file://) | Search | Commands | LSP stdio streams |
+--------------------------------------------------------------+
```

- **`editor`** compiles to Rust/WASM with a thin TypeScript host shell for browser APIs (WebGL2, DOM input, persistence, WebSocket).
- **`system`** is `slimvim-daemon`, a single binary running on the machine that owns the files. Remote editing means running the daemon on the remote host and reaching it over a tunnel or proxy. The daemon never renders UI or holds editing state.
- **Modularity:** Resources are addressed by URI scheme behind one interface. v1 implements `file://` (daemon) and `mem://` (editor-local scratch). Other schemes are future backends behind the same interface.

## 2. Inside `editor`

Everything inside `editor` runs synchronously on one thread, so editing, layout, and mode transitions never race.

### 2.1 Buffer, View, and Workspace State

- **`Buffer`:** Shared document state. Holds a UTF-8 rope, a monotonic `BufferRevision`, the `base_revision` last read from `system`, an undo tree, anchored decorations, the syntax tree, and a bounded ring buffer of recent `(BufferRevision, EditDelta)` pairs for mapping positions forward.
- **`ViewState`:** Per-window presentation of one `Buffer`. Holds its own selections, viewport, folds, and logical-to-visual line projection (soft wrap and virtual lines). Two splits on one buffer never clobber each other's cursors or wrap widths.
- **`Workspace`:** The split tree, open-buffer registry, focus, and session restore data.
- **Mutations** happen only through atomic `Transaction` values.
- **Bounded work per commit:** Layout, text shaping, and syntax highlight queries are limited to the visible viewport. Incremental parsing covers the whole document, so it runs with a step limit and falls back to the previous tree (shifted by the edit) until parsing completes during idle time.

### 2.2 Semantic Editing Intents

Views translate device input into normalized `EditIntent` values instead of forcing every device through fake keystrokes:

- **Key chords** from physical keyboards.
- **Text intents** (replace range, insert, delete, set selection, composition commit, undo, redo) from touch and IME input.
- **Command calls** by name and arguments, from keymaps and menus.

### 2.3 Compiled Plugins

v1 plugins are Rust modules compiled into `editor` against one `Plugin` trait.

- **One extension boundary:** Plugins emit `Transaction`s, view changes, overlays, and async `system` requests through a `PluginContext`. They do not reach into `Buffer` or `ViewState` internals.
- **Toggleable and configurable:** A small host bootstrap owns plugin registration, configuration, keymap precedence, and focus routing. Every plugin can be enabled, disabled, or reconfigured.
- **Error handling stays simple:** No panic isolation. Plugin code avoids panicking constructs by lint, and the local WAL recovers unsaved edits if the WASM instance crashes.

### 2.4 Syntax

v1 statically links Tree-sitter and a fixed subset of grammars of interest into the `editor` binary. Adding grammars or loading them lazily is deferred.

Unverified: building the Tree-sitter C runtime and grammars for the browser WASM target, and cancelling a parse through its progress callback. Validate both in the first spike.

### 2.5 Views

- **`WebGL2View`** (desktop and hardware-keyboard tablets): shapes visible rows into a glyph atlas and draws backgrounds, glyphs, decorations, and overlays with instanced rendering. Fonts load separately through the host shell rather than being embedded in the WASM binary.
- **`DomTouchView`** (touch-only phones): renders the visible slice of the buffer into a `contenteditable` region and lets the operating system edit it natively. After each DOM mutation, and after composition ends, it diffs the changed DOM range against the rope and commits the result as text intents (mapping UTF-16 DOM offsets to UTF-8 rope offsets). Rows holding an active selection stay pinned so OS selection handles are not lost when rows recycle. Undo and redo are the exception: the view intercepts the cancelable `historyUndo` and `historyRedo` input events and routes them to the core undo tree, so an OS undo gesture is never recorded as a new edit. The rope and undo tree remain the single source of truth.

## 3. Durability and Conflicts

- **Local WAL:** When a clean buffer first becomes dirty, the WAL stores a base snapshot. Each committed transaction then streams to the WAL in OPFS from a dedicated worker, with `pagehide` used only as a best-effort final flush. Reopening a crashed or evicted tab restores unsaved buffers from the snapshot and transactions before reconnecting.
- **Single owner per session:** A browser lock (`navigator.locks`) gives one tab ownership of a session's WAL. A second tab opening the same session gets a read-only view with an option to take over.
- **Revision identity:** `base_revision` is the file's byte length and content hash. The daemon may use mtime to skip re-hashing unchanged files, but mtime alone never causes a conflict.
- **Compare-and-swap saves:** The daemon saves atomically (write a temp file, then rename) only if the file still matches `base_revision`. On mismatch, it returns conflict metadata only. The editor fetches the current file on demand and opens an explicit conflict view: diff, keep local, adopt remote, or save as.
- **External changes:** When a watched file changes on disk, clean buffers reload automatically. Dirty buffers are flagged as externally modified and keep their local edits until the user resolves the difference.
- **File limits:** v1 rejects binary (non-UTF-8) files and files above a size cap for editing. Viewing large files in chunks is deferred.

## 4. `system` Protocol

`system` exposes asynchronous, cancelable requests over WebSocket:

1. **Resources:** `stat`, `read`, `write_cas`, `list`, `rename`, `remove`, and `watch`, contained to configured workspace roots.
2. **Search and commands:** Streaming `search` (backed by `ripgrep`) and `exec` for non-interactive commands such as `git` or formatters, with cancellation.
3. **LSP streams:** Long-lived stdio bridges to language servers on the host. The editor negotiates UTF-8 position encoding when the server supports it and converts from UTF-16 otherwise. Responses are tagged with the `BufferRevision` they were computed against and mapped forward through the delta ring buffer, or discarded if too stale. Unversioned diagnostics are treated as best effort against the last sent revision.
4. **Security:** The daemon binds to localhost by default and validates WebSocket origins. Authentication stays external (tunnel or reverse proxy).

## 5. Configuration and Theming

- Configuration (enabled plugins, plugin settings, keymaps) is a declarative file served by the daemon and cached locally.
- The host bootstrap resolves keymap precedence, multi-key chords, and pending-operator timeouts across plugins.
- One set of semantic theme tokens styles both `WebGL2View` and `DomTouchView`.

## 6. v1 Scope

**In v1:**

- `editor` in the browser with `WebGL2View` and `DomTouchView`.
- `slimvim-daemon` with `file://`, plus editor-local `mem://`.
- Plugins: modal editing, touch editing, fuzzy picker, LSP client, clipboard.
- Statically linked Tree-sitter with a fixed grammar subset.
- Local WAL and compare-and-swap saves.

**Deferred seams** (designed for, not built):

- Additional URI schemes.
- Native targets such as iOS.
- CLI and MCP clients.
- Embedded terminal (PTY) panel.
- Zen mode, file tree, and preview plugins.
- Runtime scripting and plugin capability scopes.
- Offline mode without a daemon.

## 7. Verification

- **Rust unit and fuzz tests** for `core` (transactions, undo, rope offset mapping, delta mapping).
- **Integration tests** of `editor` against a real `slimvim-daemon` (saves, conflicts, WAL recovery, LSP).
- **Playwright tests** for `WebGL2View` and for `DomTouchView` using synthetic input, composition, and mutation sequences.
- **Real-device checks** on iOS and Android for autocorrect, swipe typing, dictation, and selection handles, since browsers cannot simulate these faithfully.
- **Performance baselines:** The first spike measures edit-commit time, frame-preparation time, and payload size, then locks them in as CI regression gates (per Tenet 8).
