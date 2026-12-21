# slimvim Philosophy

`slimvim` is an editor that feels local wherever your files live and feels native on whatever device you hold, available in a browser with zero install and adaptable to native targets.

It divides the world along one hard boundary: a synchronous local **`editor`** (buffers, layout, modes, compiled plugins, and device views) and an asynchronous **`system`** layer (files, search, and command execution, whether local or remote).

## Tenets

1. **The keystroke loop is sacred.** Editing never waits on a network, a subprocess, or unbounded background work. Slow operations run beside the edit loop, never inside it.

2. **Synchronous `editor`, asynchronous `system`.** Editing state, layout, and active mode logic update synchronously in one place with no races. Asynchrony lives strictly across the `system` boundary for files, processes, and networks.

3. **Local durability and explicit conflict resolution over silent overwrite.** Unsaved local edits survive disconnects, crashes, and closed sessions. When local and external versions diverge, the user resolves the conflict explicitly rather than losing work to last-write-wins or invisible auto-merging.

4. **Small core, modular compiled plugins.** Core holds only fundamental mechanisms for text, selections, transactions, and syntax. Editing models (modal or modeless), commands, pickers, and workflows live in isolated, configurable plugin modules compiled into the binary for v1 behind one public extension boundary. Any built-in plugin can be disabled or reconfigured without touching core, preserving a clean seam for dynamic scripting later.

5. **Design for remote first, treat local as the fast case.** Every `system` file and command contract is asynchronous, fallible, and cancelable. Extensions never assume local disk latency or reliability, so remote hosts work as first-class targets rather than fragile add-ons.

6. **Respect the device.** Keyboard devices get keyboard-first editing; touch devices use the operating system's native text input (autocorrect, swipe typing, selection handles) translated into semantic editing intents rather than raw keystrokes. No device gets a port of another device's interface.

7. **Programmatic parity.** Any editing state change or command a person can trigger, an external script, CLI, or AI agent can trigger through a structured command and state interface.

8. **Latency and size budgets beat feature creep.** Responsiveness, memory use, and startup speed are enforced by measurable budgets that fail builds when exceeded.

## Anti-Patterns

- Putting file, process, or network I/O inside the synchronous edit loop.
- Splitting layout or modal editing state across asynchronous IPC boundaries.
- Constraining the UI model to a terminal character grid.
- Porting a desktop keyboard UI onto a phone touchscreen.
- Giving built-in plugins backdoor access around the extension boundary.
- Resolving conflicting edits silently.

## Non-Goals

- Runtime user scripting VM in v1 (deferred in favor of compiled Rust plugin modules and declarative configuration).
- Running existing Neovim or Emacs plugins unmodified.
- Real-time multiplayer co-editing (CRDT collaboration).
- WYSIWYG rich-text document editing.
- Hosting or orchestrating AI agents inside the editor (agents connect as external clients).

## Why Not an Existing Editor?

Each of these editors does something well. None combines a synchronous local edit loop, remote-first file and process access, zero-install browser reach, and native ergonomics across both keyboard and touch devices:

- **Neovim or Emacs over the network (thin client):** The editor runs remotely, so modal commands, scrolling, and UI plugins pay full network round-trip latency. Speculative local echo only hides plain character insertion.
- **Neovim or Emacs compiled to WebAssembly:** Moves the engine local without the ecosystem, because most plugins assume synchronous local POSIX files and subprocesses. Both retain a terminal-grid display model unsuited to mobile touch input, and GNU Emacs lacks a decoupled GUI protocol.
- **VS Code Web and Codespaces:** Matches the local-editor, remote-host split, but isolates extensions in an asynchronous host that cannot cleanly own synchronous modal editing policies, and uses desktop textarea input workarounds that fight mobile touch OS features.
- **Zed:** Shares the compiled-Rust, synchronous local core and remote editing model, which validates this direction. It targets native desktop OSes only, with no browser or mobile touch surface.
- **Helix:** Demonstrates a clean Rust core and selection-first modal design, built strictly as a local terminal application without browser, touch, or first-class remote host abstractions.
- **CodeMirror 6:** Provides a clean synchronous transaction state model and works well on mobile DOM input, making it useful prior art (or a touch-surface reference), though it is a browser DOM component rather than a cross-surface editor and `system` architecture.
- **Xi Editor:** Pursued a Rust core with decoupled frontends and plugins over asynchronous RPC, and stalled because splitting line-wrap layout and modal edits across async boundaries made basic editing fragile. `slimvim` treats Xi as a direct warning, keeping layout, modes, and plugins synchronous inside `editor` and placing the async seam strictly at `system`.

Background experiments informing this philosophy live in [jarredbarber/webnvim](https://github.com/jarredbarber/webnvim).
