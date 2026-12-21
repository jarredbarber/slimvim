import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkPayloadBudgets } from '../../scripts/check-budgets.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeTempDist({ wasmBytes = 1024, extraFontOutsideFontsDir = false } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'slimvim-budget-test-'));
  const wasmPkgPath = path.join(dir, 'slimvim_wasm_bg.wasm');
  const distDir = path.join(dir, 'dist');
  const assetsDir = path.join(distDir, 'assets');
  const fontsDir = path.join(distDir, 'fonts');

  fs.mkdirSync(assetsDir, { recursive: true });
  fs.mkdirSync(fontsDir, { recursive: true });

  const wasmBuf = Buffer.alloc(wasmBytes, 0x61);
  fs.writeFileSync(wasmPkgPath, wasmBuf);
  fs.writeFileSync(path.join(assetsDir, 'slimvim_wasm_bg-test.wasm'), wasmBuf);
  fs.writeFileSync(path.join(assetsDir, 'index-test.js'), 'console.log("slimvim");\n');
  fs.writeFileSync(path.join(distDir, 'index.html'), '<!doctype html><html></html>\n');
  fs.writeFileSync(path.join(fontsDir, 'JetBrainsMono-Regular.ttf'), Buffer.alloc(512, 0x42));
  fs.writeFileSync(path.join(fontsDir, 'SymbolsNerdFontMono-Regular.ttf'), Buffer.alloc(512, 0x43));

  if (extraFontOutsideFontsDir) {
    fs.writeFileSync(path.join(assetsDir, 'leaked.ttf'), Buffer.alloc(128, 0x44));
  }

  return {
    dir,
    wasmPkgPath,
    distDir,
    cleanup: () => fs.rmSync(dir, { recursive: true, force: true }),
  };
}

test('checkPayloadBudgets passes against current built repo artifacts and docs/budgets.json', () => {
  const result = checkPayloadBudgets({ repoRoot: REPO_ROOT });
  assert.equal(result.ok, true, result.errors.join('\n'));
  assert.ok(result.wasm.rawBytes > 0);
  assert.ok(result.wasm.gzipBytes > 0);
  assert.ok(result.webDistExternalFontFree.rawBytes > 0);
  assert.ok(result.webDistExternalFontFree.gzipBytes > 0);
  assert.ok(result.fontFiles.length >= 2);
});

test('checkPayloadBudgets fails clearly when WASM raw or gzip ceiling is lowered', () => {
  const fixture = makeTempDist({ wasmBytes: 4096 });
  try {
    const rawFail = checkPayloadBudgets({
      repoRoot: REPO_ROOT,
      wasmPath: fixture.wasmPkgPath,
      distDir: fixture.distDir,
      verifyDocsSync: false,
      manifestOverride: {
        payload: {
          wasm: { rawBytesCeiling: 1000, gzipBytesCeiling: 100000 },
          webDistExternalFontFree: { rawBytesCeiling: 100000, gzipBytesCeiling: 100000 },
        },
      },
    });
    assert.equal(rawFail.ok, false);
    assert.match(rawFail.errors.join('\n'), /WASM raw bytes/i);

    const gzFail = checkPayloadBudgets({
      repoRoot: REPO_ROOT,
      wasmPath: fixture.wasmPkgPath,
      distDir: fixture.distDir,
      verifyDocsSync: false,
      manifestOverride: {
        payload: {
          wasm: { rawBytesCeiling: 100000, gzipBytesCeiling: 10 },
          webDistExternalFontFree: { rawBytesCeiling: 100000, gzipBytesCeiling: 100000 },
        },
      },
    });
    assert.equal(gzFail.ok, false);
    assert.match(gzFail.errors.join('\n'), /WASM gzip-9 bytes/i);
  } finally {
    fixture.cleanup();
  }
});

test('checkPayloadBudgets fails clearly when external-font-free web/dist gzip ceiling is lowered', () => {
  const fixture = makeTempDist({ wasmBytes: 2048 });
  try {
    const res = checkPayloadBudgets({
      repoRoot: REPO_ROOT,
      wasmPath: fixture.wasmPkgPath,
      distDir: fixture.distDir,
      verifyDocsSync: false,
      manifestOverride: {
        payload: {
          wasm: { rawBytesCeiling: 100000, gzipBytesCeiling: 100000 },
          webDistExternalFontFree: { rawBytesCeiling: 100000, gzipBytesCeiling: 20 },
        },
      },
    });
    assert.equal(res.ok, false);
    assert.match(res.errors.join('\n'), /web\/dist external-font-free gzip-9 bytes/i);
  } finally {
    fixture.cleanup();
  }
});

test('checkPayloadBudgets fails if a font file is emitted outside web/dist/fonts/', () => {
  const fixture = makeTempDist({ wasmBytes: 1024, extraFontOutsideFontsDir: true });
  try {
    const res = checkPayloadBudgets({
      repoRoot: REPO_ROOT,
      wasmPath: fixture.wasmPkgPath,
      distDir: fixture.distDir,
      verifyDocsSync: false,
      manifestOverride: {
        payload: {
          wasm: { rawBytesCeiling: 100000, gzipBytesCeiling: 100000 },
          webDistExternalFontFree: { rawBytesCeiling: 100000, gzipBytesCeiling: 100000 },
        },
      },
    });
    assert.equal(res.ok, false);
    assert.match(res.errors.join('\n'), /outside web\/dist\/fonts/i);
  } finally {
    fixture.cleanup();
  }
});
