---
name: ticket-execute
description: Implement a triaged slimvim GitHub issue inside an external git worktree using red-green TDD, verify all affected seams, and open a PR.
---

# Ticket Execute

Deliver a complete vertical slice for one GitHub issue inside its assigned external git worktree (`/tmp/slimvim-worktrees/<slug>`).

## Steps

1. Read `AGENTS.md`, `docs/ARCHITECTURE.md`, and the target issue with its Agent Brief (`gh issue view <num> --repo jarredbarber/slimvim --comments`).
2. Confirm `pwd`, `git status`, and `git branch --show-current` point to the assigned external worktree and feature branch.
3. Inspect existing shared modules first (shared protocol crate, `path_guard`, `slimvim-core` transactions/intents, `PluginContext`, TypeScript host shell) and extend them in place.
4. Write failing tests first (*red*) at the highest applicable seams:
   - Rust `core` and plugin unit/fuzz tests (`cargo test --workspace`).
   - Daemon integration tests against a real `slimvim-daemon` over an isolated temp workspace root.
   - Playwright E2E tests (`WebGL2View`, `DomTouchView`, OPFS WAL) against a live `slimvim-daemon`.
5. Implement until every affected build, lint, typecheck, and test suite is *green* inside the worktree (building gitignored WASM and web assets inside the worktree whenever those packages exist).
6. Confirm `git ls-files .agents/skills/deploy-*` is empty, commit focused changes, push (`git push -u origin <branch>`), and open a PR (`gh pr create --repo jarredbarber/slimvim --base main`) with `Closes #<num>` in the body.

## Completion Criterion

All affected Rust, WASM, TypeScript, and Playwright checks pass in the worktree, zero gitignored deploy files are tracked, the branch is pushed, and the PR is open with `Closes #<num>`.
