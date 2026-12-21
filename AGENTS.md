# slimvim

Local-first browser editor (`editor` in Rust/WASM + TypeScript host shell) paired with an asynchronous host daemon (`slimvim-daemon`, `jarredbarber/slimvim`).

## Design References

- [`docs/PHILOSOPHY.md`](docs/PHILOSOPHY.md): Read when evaluating feature scope, trade-offs, extension boundaries, conflict handling, or device ergonomics.
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): Read when designing crates, `Buffer`/`ViewState`/`Workspace` state, `EditIntent`s, compiled `Plugin` modules, `WebGL2View`/`DomTouchView`, OPFS WAL durability, or the `system` WebSocket protocol.

## Single Sources of Truth & Invariants

- **Shared protocol crate**: Keep wire types, URI request/response envelopes, and revision identifiers in one shared protocol crate imported by both `editor` and `slimvim-daemon`.
- **Workspace containment (`path_guard`)**: Route every `slimvim-daemon` filesystem operation through one canonical root-containment resolver (`resolve_within_root`).
- **Mutation boundary**: Mutate `Buffer` and `ViewState` exclusively through atomic `Transaction`s; plugins interact solely through `PluginContext`.
- **Panic-free WASM `editor`**: Enforce lint rules against panicking Indexing/unwrap constructs across `editor` and compiled plugins (`panic = "abort"` traps the entire WASM instance).
- **WASM linear-memory views**: Construct fresh `TypedArray` views over `memory.buffer` per draw call in the TypeScript/WebGL2 host shell so `memory.grow()` allocations cannot leave detached views.

## Testing Seams

1. **Rust core & plugins (`cargo test --workspace`)**: Unit and property/fuzz tests covering rope edits, undo trees, UTF-16 to UTF-8 offset mapping, `(BufferRevision, EditDelta)` forward mapping, and plugin hooks.
2. **Daemon integration**: Real `slimvim-daemon` bound to ephemeral localhost ports (`127.0.0.1:0`) against isolated temp directories (atomic `write_cas`, conflict detection, file watching, search, and LSP stdio streams).
3. **Browser E2E (Playwright)**: Headless Chromium with SwiftShader WebGL2 flags (`--use-gl=angle --use-angle=swiftshader --enable-unsafe-swiftshader`) testing `WebGL2View`, `DomTouchView` DOM-mutation/IME/`historyUndo` reconciliation, and OPFS WAL crash recovery against a live `slimvim-daemon`.

## Git, Worktree, and GitHub Conventions

- **External worktrees**: Create ticket worktrees outside the repo root (for example `/tmp/slimvim-worktrees/<ticket-slug>`) so temporary directories stay out of `git status`. Remove the worktree and local branch when merging its PR.
- **Gitignored deploy skills**: Keep host-specific deployment scripts under `.agents/skills/deploy-*/` (gitignored); verify `git ls-files .agents/skills/deploy-*` is empty before committing.
- **Self-authored PR reviews**: `gh` authenticates as repo owner `jarredbarber`, where `--approve` and `--request-changes` fail on self-authored PRs. Submit reviews via `gh pr review <pr> --repo jarredbarber/slimvim --comment --body "Verdict: APPROVE ..."` (or `"Verdict: REQUEST_CHANGES ..."`).

## Workflow Skills

Project-local workflows live in `.agents/skills/`:
- `ticket-triage`: Categorize a GitHub issue, split `needs-human` items, and post an Agent Brief.
- `ticket-execute`: Implement a triaged issue via TDD in an external git worktree and open a PR.
- `ticket-review`: Verify builds/tests in the PR worktree, audit DRY/YAGNI/security, and post a verdict comment.
- `epic-review`: Audit integrated `main` after an epic for DRY violations, dead code, race/lifetime bugs, and budget drift.
