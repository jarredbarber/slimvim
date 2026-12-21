import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import init, {
  spike_ping,
  supportedLanguageIds,
  sampleSourceForLanguage,
  WasmSyntaxSession,
} from '../../web/src/wasm-pkg/slimvim_wasm.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const wasmPath = path.resolve(__dirname, '../../web/src/wasm-pkg/slimvim_wasm_bg.wasm');

const wasmBytes = fs.readFileSync(wasmPath);
await init({ module_or_path: wasmBytes });

test('wasm module exports expected baseline ping and all 11 languages', () => {
  assert.equal(spike_ping(), 42);
  const langs = supportedLanguageIds();
  assert.deepEqual(langs, [
    'markdown',
    'markdown_inline',
    'rust',
    'typescript',
    'tsx',
    'javascript',
    'lua',
    'python',
    'json',
    'toml',
    'bash',
  ]);
});

test('all 11 languages parse cleanly and return highlight spans in WASM', () => {
  for (const lang of supportedLanguageIds()) {
    const src = sampleSourceForLanguage(lang);
    const session = new WasmSyntaxSession(lang);
    const t0 = performance.now();
    const report = session.parse(src, null);
    const parseMs = performance.now() - t0;

    const t1 = performance.now();
    const hlCount = session.highlightCount(src, 0, src.length);
    const hlMs = performance.now() - t1;

    assert.equal(report.completed, true, `${lang} did not complete`);
    assert.equal(report.canceled, false, `${lang} unexpectedly canceled`);
    assert.equal(report.has_tree, true, `${lang} missing tree`);
    assert.equal(report.root_has_error, false, `${lang} had parse errors`);
    assert.ok(report.node_count > 1, `${lang} node count too low`);
    assert.ok(hlCount > 0, `${lang} highlight count was 0`);

    console.log(
      `[wasm] ${lang.padEnd(16)} nodes=${String(report.node_count).padEnd(4)} spans=${String(hlCount).padEnd(4)} parseMs=${parseMs.toFixed(3)} hlMs=${hlMs.toFixed(3)}`
    );
    session.free();
  }
});

test('incremental edit, progress-callback cancellation, shifted fallback, and parser reuse in WASM', () => {
  for (const lineCount of [400, 2000]) {
    let largeRust = '';
    for (let i = 0; i < lineCount; i++) {
      largeRust += `pub fn func_${i}(x: i32) -> i32 { let y = x + ${i}; y * 2 }\n`;
    }

    const session = new WasmSyntaxSession('rust');

    const tCold0 = performance.now();
    const initial = session.parse(largeRust, null);
    const coldMs = performance.now() - tCold0;
    assert.equal(initial.completed, true);
    assert.equal(initial.root_has_error, false);

    const header = '// header comment\n';
    const modified1 = header + largeRust;

    const tInc0 = performance.now();
    const inc = session.editAndReparse(0, 0, header.length, 0, 0, 0, 0, 1, 0, modified1, null);
    const incMs = performance.now() - tInc0;
    assert.equal(inc.completed, true);
    assert.equal(inc.root_has_error, false);

    const modified2 = header + modified1;
    const tCancel0 = performance.now();
    const canceled = session.editAndReparse(0, 0, header.length, 0, 0, 0, 0, 1, 0, modified2, 1);
    const cancelMs = performance.now() - tCancel0;

    assert.equal(canceled.completed, false);
    assert.equal(canceled.canceled, true);
    assert.ok(canceled.progress_callbacks >= 1);
    assert.equal(canceled.has_tree, true);
    assert.equal(session.treeStartByte(), header.length);

    const tRec0 = performance.now();
    const recovered = session.parse(modified2, null);
    const recMs = performance.now() - tRec0;
    assert.equal(recovered.completed, true);
    assert.equal(recovered.canceled, false);
    assert.equal(recovered.root_has_error, false);
    assert.equal(session.treeStartByte(), 0);

    console.log(
      `[wasm bench rust_${lineCount}] bytes=${largeRust.length} coldMs=${coldMs.toFixed(3)} incMs=${incMs.toFixed(3)} cancelMs=${cancelMs.toFixed(3)} recoverMs=${recMs.toFixed(3)}`
    );
    session.free();
  }
});

test('highlightCount does not trap on truncated source or inverted byte bounds in WASM', () => {
  const session = new WasmSyntaxSession('rust');
  const report = session.parse('pub fn foo() { let CONST = 1; }', null);
  assert.equal(report.completed, true);

  // Truncated source against stale syntax tree (triggers #match? predicates in tree-sitter-rust)
  const truncatedCount = session.highlightCount('x', 0, 100);
  assert.ok(truncatedCount >= 0);

  // Inverted bounds (start > end) must clamp cleanly without trapping
  const invertedCount = session.highlightCount('pub fn foo() { let CONST = 1; }', 20, 5);
  assert.equal(invertedCount, 0);

  session.free();
});
