---
name: epic-review
description: Audit slimvim main holistically at the end of an epic for DRY violations, dead code, race or lifetime bugs, test gaps, and performance budget regressions.
---

# Epic Review

Perform a cross-cutting audit of `main` once an Epic's implementation tickets are merged.

## Steps

1. Pull clean `origin/main` and read `docs/PHILOSOPHY.md`, `docs/ARCHITECTURE.md`, the Epic issue, and its closed child tickets.
2. Run the full verification and benchmark suite across Rust, WASM, TypeScript, and Playwright on `main`.
3. Audit across crate and package boundaries for:
   - **DRY violations**: Repeated schemas, path checks, UTF-16/UTF-8 conversions, input/intent encoders, or UI/theme tokens.
   - **Dead code & YAGNI**: Unused items, stale helpers, or deferred-seam scaffolding beyond v1 scope.
   - **Correctness & lifetimes**: Panicking code paths in WASM crates, stale `TypedArray` views across WASM allocations, WAL/lock races, or leaked child processes/streams in `slimvim-daemon`.
   - **Test & budget gaps**: Missing external-behavior coverage or regressions against recorded commit-time, frame-prepare, and payload baselines.
4. File a `ready-for-agent` issue (`bug` or `refactor`, linked to the Epic) for every concrete finding.
5. Post a concise audit report comment on the Epic Review issue summarizing suite results and linked follow-up tickets.

## Completion Criterion

Full verification suite green on `main`, every cross-cutting defect or cleanup filed as a `ready-for-agent` issue, and the audit summary comment posted on the Epic Review issue.
