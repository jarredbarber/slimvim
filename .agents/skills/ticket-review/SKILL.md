---
name: ticket-review
description: Audit a slimvim PR diff and run verification suites in its worktree for acceptance criteria, correctness, DRY, YAGNI, and security.
---

# Ticket Review

Independently verify and audit an open PR on `jarredbarber/slimvim` before merge.

## Steps

1. Read `AGENTS.md`, `docs/PHILOSOPHY.md`, `docs/ARCHITECTURE.md`, the linked issue + Agent Brief (`gh issue view <num> --repo jarredbarber/slimvim --comments`), and the full diff (`gh pr diff <pr> --repo jarredbarber/slimvim`).
2. Execute all applicable build, clippy/lint, typecheck, and test commands inside the PR worktree. Base every approval on passing command output.
3. Audit every changed file across five dimensions:
   - **Acceptance criteria**: Every criterion in the issue and Agent Brief is met and verified by automated tests.
   - **Correctness & lifetimes**: UTF-16/UTF-8 boundary math, panic-free `editor`/plugin code paths, fresh per-draw WASM linear-memory views, WAL/tab-lock safety, and async cancellation/revision handling.
   - **DRY**: Single source of truth preserved for wire schemas, `path_guard`, `EditIntent` translation, and theme/config tokens.
   - **YAGNI & zero dead code**: Only requested v1 scope implemented, with zero unused types, exports, or dependencies.
   - **Security**: Workspace root containment via `path_guard` on all `file://` endpoints and WebSocket `Origin` validation on `slimvim-daemon`.
4. File separate `ready-for-agent` issues for any valid out-of-scope improvements discovered during review.
5. Post the PR review comment using `gh pr review <pr> --repo jarredbarber/slimvim --comment --body "Verdict: APPROVE ..."` or `"Verdict: REQUEST_CHANGES ..."` listing exact defects to fix.

## Completion Criterion

Verification suites executed in the worktree, out-of-scope follow-ups filed, and a `Verdict: APPROVE` or `Verdict: REQUEST_CHANGES` review comment posted on PR `#<pr>`.
