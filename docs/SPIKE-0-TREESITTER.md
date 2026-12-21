# Spike 0: Static Tree-sitter + 7 Grammars on `wasm32-unknown-unknown`

**Verdict: GO.** Statically linking `tree-sitter` 0.27.3 and all 7 v1 language families (11 languages) compiles cleanly to `wasm32-unknown-unknown`, produces a 1,197,598-byte (~1.14 MiB) gzipped `.wasm` binary with zero embedded fonts and zero `env`/WASI imports, parses and highlights every grammar, and cancels mid-parse via `ParseOptions::progress_callback` without trapping.

## 1. Crate Matrix and Grammar Selection

| Family | Crate & Version | Languages | Notes |
| --- | --- | --- | --- |
| Runtime | `tree-sitter = "0.27.3"` | Core parser + query engine | Includes `wasm-stdlib` and `wasm_allocator.rs` |
| Language ABI | `tree-sitter-language = "0.1.9"` | `LanguageFn` | Shared ABI across all grammar crates |
| Markdown | `tree-sitter-md = "0.5.4"` | `markdown`, `markdown_inline` | Pure C `scanner.c` (avoids C++ in `tree-sitter-markdown 0.7.1`) |
| Rust | `tree-sitter-rust = "0.24.2"` | `rust` | Pure C parser + scanner |
| TS / JS | `tree-sitter-typescript = "0.23.2"`, `tree-sitter-javascript = "0.25.0"` | `typescript`, `tsx`, `javascript` | TS combines JS + TS highlight queries; TSX adds JSX query |
| Lua | `tree-sitter-lua = "=0.2.0"` | `lua` | Pinned to avoid `0.4+` build script hitting `#error` on `tree-sitter-language 0.1.9` |
| Python | `tree-sitter-python = "0.25.0"` | `python` | Pure C parser + scanner |
| JSON / TOML | `tree-sitter-json = "0.24.8"`, `tree-sitter-toml-ng = "0.7.0"` | `json`, `toml` | Pure C parser + TOML scanner |
| Bash | `tree-sitter-bash = "0.25.1"` | `bash` | Pure C parser + scanner |

Two compatibility constraints shaped crate selection:

1. `tree-sitter-markdown` 0.7.1 uses a C++ scanner (`scanner.cc`), whereas `tree-sitter-md` 0.5.4 uses pure C (`scanner.c`) for both block and inline grammars and requires no C++ standard library on `wasm32-unknown-unknown`.
2. `tree-sitter-lua` 0.4.1 and 0.5.0 compile `stdio.c`, `stdlib.c`, and `string.c` from `DEP_TREE_SITTER_LANGUAGE_WASM_SRC`, which in `tree-sitter-language` 0.1.9 contain an intentional `#error` directive for `tree-sitter` 0.26 compatibility. Pinning `tree-sitter-lua = "=0.2.0"` compiles only `parser.c` and `scanner.c` and relies on `tree-sitter` 0.27.3's built-in `wasm-stdlib`.

## 2. Reproducible Toolchain Setup

Verified host toolchain:

- `rustc 1.96.0` (`wasm32-unknown-unknown` target installed via `rustup target add wasm32-unknown-unknown`)
- `cargo 1.96.0`
- `wasm-pack 0.15.0`
- Homebrew `llvm 23.1.8` (`/opt/homebrew/opt/llvm/bin/clang` and `llvm-ar`)
- `node v25.2.1`

Apple `/usr/bin/clang` (17.0.0) rejects `--target=wasm32-unknown-unknown`. Installing Homebrew `llvm` provides `clang` and `llvm-ar` with WebAssembly target support:

```sh
brew install llvm
rustup target add wasm32-unknown-unknown
```

While `tree-sitter` 0.27.3 compiles its own `wasm-stdlib` and forwards `malloc`/`calloc`/`realloc`/`free`/`abort` to Rust's global allocator (`wasm_allocator.rs`), eight grammar crates (`bash`, `javascript`, `json`, `lua` 0.2.0, `python`, `rust`, `toml-ng`, `typescript`) do not add `DEP_TREE_SITTER_LANGUAGE_WASM_HEADERS` to their `cc::Build` include path. The repository includes minimal standard headers under `wasm-sysroot/include/` (`assert.h`, `ctype.h`, `endian.h`, `inttypes.h`, `stdint.h`, `stdio.h`, `stdlib.h`, `string.h`, `wchar.h`, `wctype.h`).

Required environment variables when invoking `cargo` or `wasm-pack` for `wasm32-unknown-unknown`:

```sh
export CC_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/clang
export AR_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/llvm-ar
export CFLAGS_wasm32_unknown_unknown="--sysroot=$PWD/wasm-sysroot"
```

The script `scripts/build-wasm.sh` auto-detects LLVM `clang`/`llvm-ar`, sets `CFLAGS_wasm32_unknown_unknown`, and builds `web/src/wasm-pkg`:

```sh
./scripts/build-wasm.sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
node --test tests/wasm/verify_wasm.mjs
```

Inspecting `WebAssembly.Module.imports(mod)` on `web/src/wasm-pkg/slimvim_wasm_bg.wasm` confirms zero `env` or WASI imports; only the three standard `wasm-bindgen` glue imports are present.

## 3. WASM Size Measurements

Release profile configuration: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `wasm-opt = false`, zero embedded fonts.

| Artifact | Raw Bytes | Gzipped Bytes (`gzip -9`) | Notes |
| --- | ---: | ---: | --- |
| Baseline (`--no-default-features`) | 18,606 | 7,587 | Empty `wasm-bindgen` shell without Tree-sitter |
| Full 7-family WASM (11 languages) | 8,342,185 | 1,197,598 | Includes Tree-sitter runtime, 11 grammars, and highlight queries |

Per-grammar C static archive sizes under `target/wasm32-unknown-unknown/release/build/*/out/`:

| Archive | Size |
| --- | ---: |
| `libtree-sitter-typescript.a` (TS + TSX) | 2.8 MiB |
| `libtree-sitter-bash.a` | 1.4 MiB |
| `libtree-sitter-rust.a` | 1.1 MiB |
| `libtree-sitter-markdown.a` (block + inline) | 861 KiB |
| `libtree-sitter-python.a` | 461 KiB |
| `libtree-sitter-javascript.a` | 421 KiB |
| `libtree-sitter.a` (runtime + `wasm-stdlib`) | 202 KiB |
| `libtree-sitter-lua.a` | 55 KiB |
| `libtree-sitter-toml.a` | 30 KiB |
| `libtree-sitter-json.a` | 7.9 KiB |

Sparse parser state tables compress at roughly 7:1 under gzip, bringing the full 8.34 MB raw binary down to 1.14 MiB on the wire.

## 4. Parse, Highlight, and Cancellation Latencies

### 4.1 Sample Parse and Highlight (Native Release vs Node V8 WASM)

| Language | Input Bytes | Nodes | Highlight Spans | Native Parse (ms) | Native Highlight (ms) | WASM Parse (ms) | WASM Highlight (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `markdown` | 46 | 21 | 10 | 0.100 | 0.018 | 6.731 | 0.892 |
| `markdown_inline` | 67 | 21 | 14 | 0.153 | 0.021 | 5.849 | 0.110 |
| `rust` | 67 | 33 | 17 | 0.051 | 0.066 | 1.122 | 1.541 |
| `typescript` | 75 | 33 | 21 | 0.068 | 0.041 | 1.495 | 0.130 |
| `tsx` | 95 | 50 | 36 | 0.091 | 0.062 | 1.929 | 0.246 |
| `javascript` | 46 | 22 | 16 | 0.032 | 0.033 | 1.668 | 0.096 |
| `lua` | 88 | 47 | 33 | 0.034 | 0.034 | 0.507 | 0.095 |
| `python` | 53 | 27 | 15 | 0.032 | 0.023 | 1.358 | 0.084 |
| `json` | 54 | 30 | 9 | 0.012 | 0.008 | 0.170 | 0.025 |
| `toml` | 44 | 17 | 11 | 0.013 | 0.008 | 0.587 | 0.054 |
| `bash` | 57 | 17 | 7 | 0.144 | 0.018 | 8.961 | 0.061 |

Session initialization (`Query::new`) took 20.656 ms for `rust`, 20.030 ms for `typescript`, and 22.354 ms for `tsx` on native release due to compiling query regexes; all other languages initialized in 0.053 ms to 8.268 ms.

### 4.2 Large-File Cold, Incremental, and Canceled Parses

Test input: generated Rust source files (`400` functions = 22,980 bytes / 12,001 nodes; `2000` functions = 117,780 bytes / 60,001 nodes), prepending an 18-byte line comment (`// header comment\n`).

| Benchmark | Native Release (ms) | V8 WASM (ms) | Outcome |
| --- | ---: | ---: | --- |
| `rust_400` cold parse | 4.067 | 14.337 | Completed, 12,001 nodes |
| `rust_400` incremental edit | 0.867 | 2.846 | Completed, 12,003 nodes |
| `rust_400` canceled (`max_progress_steps = 1`) | 0.741 | 1.960 | Returned `None` after 1 callback; kept shifted tree (`start_byte = 18`) |
| `rust_400` recovery parse | - | 3.274 | Reused same `Parser`; completed cleanly (`start_byte = 0`) |
| `rust_2000` cold parse | 20.132 | 41.502 | Completed, 60,001 nodes |
| `rust_2000` incremental edit | 4.185 | 8.417 | Completed, 60,003 nodes |
| `rust_2000` canceled (`max_progress_steps = 1`) | 3.589 | 6.695 | Returned `None` after 1 callback; kept shifted tree (`start_byte = 18`) |
| `rust_2000` recovery parse | - | 8.245 | Reused same `Parser`; completed cleanly (`start_byte = 0`) |

In `tree-sitter` 0.27.3 (`src/parser.c`), `ts_parser__check_progress` invokes `ParseOptions::progress_callback` every `OP_COUNT_PER_PARSER_CALLBACK_CHECK = 100` parser operations. Returning `ControlFlow::Break(())` aborts parsing cleanly, returns `None`, leaves the `InputEdit`-shifted previous `Tree` valid for fallback highlighting, never panics or traps under `panic = "abort"`, and leaves `Parser` ready for subsequent parses.

## 5. Recommendations for `SyntaxEngine` (`#8`) and Fallback Plan

1. **Cache compiled `Query` objects per `SyntaxLanguage`:** Compiling `HIGHLIGHTS_QUERY` once lazily in a shared language registry eliminates the ~20 ms per-buffer initialization cost on Rust, TypeScript, and TSX.
2. **Budgeted per-commit parsing:** Run `edit_and_reparse` with a bounded `max_progress_steps` (for example 2 to 5 callbacks, keeping per-edit parse work under ~5 to 10 ms in WASM). If canceled, render using the `InputEdit`-shifted fallback `Tree` and schedule full re-parse during idle time.
3. **Viewport-bounded highlighting:** Always configure `QueryCursor::set_byte_range(visible_start..visible_end)` so highlight latency scales with visible lines rather than file size.
4. **CI budget gates:** Lock a gzipped WASM size ceiling based on this Spike 0 baseline (1.14 MiB gzipped for syntax + core shell; adjust once `slimvim-core`, `slimvim-render`, and `slimvim-plugins` link in, while keeping fonts external).
5. **Fallback if future grammars exceed budget:** `tree-sitter-typescript` (2.8 MiB `.a`) and `tree-sitter-bash` (1.4 MiB `.a`) account for over half of the static grammar archive weight. If v1+ expands to many more languages, gate optional grammars behind Cargo features or move heavy grammars to lazy `.wasm` side-modules post-v1.
