import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const DEFAULT_REPO_ROOT = path.resolve(__dirname, '..');
const FONT_EXT_RE = /\.(ttf|otf|woff2?)$/i;

function walkFiles(dirPath) {
  const out = [];
  const entries = fs.readdirSync(dirPath, { withFileTypes: true });
  for (const entry of entries) {
    const full = path.join(dirPath, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkFiles(full));
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out.sort();
}

function gzip9Size(buf) {
  return zlib.gzipSync(buf, { level: 9 }).length;
}

function measureFile(filePath) {
  const buf = fs.readFileSync(filePath);
  return {
    rawBytes: buf.length,
    gzipBytes: gzip9Size(buf),
    buf,
  };
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function containsNumberInMarkdown(mdText, value) {
  const candidates = new Set([String(value), Number(value).toLocaleString('en-US')]);
  if (Number.isInteger(value)) {
    candidates.add(`${value}.0`);
  }
  for (const candidate of candidates) {
    const re = new RegExp(`(?<![0-9.,])${escapeRegExp(candidate)}(?![0-9.,])`);
    if (re.test(mdText)) return true;
  }
  return false;
}

/**
 * Verify WASM and external-font-free `web/dist` payload sizes against `docs/budgets.json`.
 */
export function checkPayloadBudgets(options = {}) {
  const repoRoot = options.repoRoot ?? DEFAULT_REPO_ROOT;
  const manifestPath = options.manifestPath ?? path.join(repoRoot, 'docs', 'budgets.json');
  const wasmPath =
    options.wasmPath ?? path.join(repoRoot, 'web', 'src', 'wasm-pkg', 'slimvim_wasm_bg.wasm');
  const distDir = options.distDir ?? path.join(repoRoot, 'web', 'dist');
  const docsPath = options.docsPath ?? path.join(repoRoot, 'docs', 'BUDGETS.md');
  const verifyDocsSync = options.verifyDocsSync ?? true;

  const manifest =
    options.manifestOverride ?? JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  const wasmBudget = manifest.payload.wasm;
  const distBudget = manifest.payload.webDistExternalFontFree;

  const errors = [];

  if (!fs.existsSync(wasmPath)) {
    errors.push(`Missing WASM artifact: ${wasmPath}`);
  }
  if (!fs.existsSync(distDir)) {
    errors.push(`Missing web/dist directory: ${distDir}`);
  }

  let wasmStats = { rawBytes: 0, gzipBytes: 0 };
  let wasmBuf = Buffer.alloc(0);
  if (errors.length === 0) {
    const measured = measureFile(wasmPath);
    wasmStats = { rawBytes: measured.rawBytes, gzipBytes: measured.gzipBytes };
    wasmBuf = measured.buf;

    if (wasmStats.rawBytes > wasmBudget.rawBytesCeiling) {
      errors.push(
        `WASM raw bytes ${wasmStats.rawBytes} exceeds ceiling ${wasmBudget.rawBytesCeiling} (${wasmPath})`,
      );
    }
    if (wasmStats.gzipBytes > wasmBudget.gzipBytesCeiling) {
      errors.push(
        `WASM gzip-9 bytes ${wasmStats.gzipBytes} exceeds ceiling ${wasmBudget.gzipBytesCeiling} (${wasmPath})`,
      );
    }
  }

  let distStats = { rawBytes: 0, gzipBytes: 0, fileCount: 0 };
  const fontFiles = [];

  if (fs.existsSync(distDir)) {
    const allDistFiles = walkFiles(distDir);
    const fontsRoot = `${path.join(distDir, 'fonts')}${path.sep}`;
    const nonFontFiles = [];

    for (const filePath of allDistFiles) {
      if (filePath.startsWith(fontsRoot)) {
        fontFiles.push(path.relative(distDir, filePath));
        continue;
      }
      if (FONT_EXT_RE.test(filePath)) {
        errors.push(
          `Font asset emitted outside web/dist/fonts/: ${path.relative(distDir, filePath)}`,
        );
      }
      nonFontFiles.push(filePath);
    }

    if (!fontFiles.some((f) => f.endsWith('.ttf'))) {
      errors.push('Expected external .ttf fonts inside web/dist/fonts/');
    }

    const distWasms = nonFontFiles.filter((f) => f.endsWith('.wasm'));
    if (distWasms.length === 0) {
      errors.push('Expected built .wasm asset inside web/dist/assets/');
    } else if (wasmBuf.length > 0) {
      for (const distWasm of distWasms) {
        if (!fs.readFileSync(distWasm).equals(wasmBuf)) {
          errors.push(
            `Built web/dist WASM (${path.relative(distDir, distWasm)}) does not match ${wasmPath}`,
          );
        }
      }
    }

    for (const filePath of nonFontFiles) {
      const m = measureFile(filePath);
      distStats.rawBytes += m.rawBytes;
      distStats.gzipBytes += m.gzipBytes;
      distStats.fileCount += 1;
    }

    if (distStats.rawBytes > distBudget.rawBytesCeiling) {
      errors.push(
        `web/dist external-font-free raw bytes ${distStats.rawBytes} exceeds ceiling ${distBudget.rawBytesCeiling}`,
      );
    }
    if (distStats.gzipBytes > distBudget.gzipBytesCeiling) {
      errors.push(
        `web/dist external-font-free gzip-9 bytes ${distStats.gzipBytes} exceeds ceiling ${distBudget.gzipBytesCeiling}`,
      );
    }
  }

  if (verifyDocsSync) {
    if (!fs.existsSync(docsPath)) {
      errors.push(`Missing budget documentation: ${docsPath}`);
    } else {
      const md = fs.readFileSync(docsPath, 'utf8');
      const requiredCeilings = [
        ['wasm.rawBytesCeiling', wasmBudget.rawBytesCeiling],
        ['wasm.gzipBytesCeiling', wasmBudget.gzipBytesCeiling],
        ['webDistExternalFontFree.rawBytesCeiling', distBudget.rawBytesCeiling],
        ['webDistExternalFontFree.gzipBytesCeiling', distBudget.gzipBytesCeiling],
        ['swiftshader.keystrokeCommit.p50MsCeiling', manifest.swiftshader.keystrokeCommit.p50MsCeiling],
        ['swiftshader.keystrokeCommit.p95MsCeiling', manifest.swiftshader.keystrokeCommit.p95MsCeiling],
        ['swiftshader.framePrepare.p50MsCeiling', manifest.swiftshader.framePrepare.p50MsCeiling],
        ['swiftshader.framePrepare.p95MsCeiling', manifest.swiftshader.framePrepare.p95MsCeiling],
      ];
      for (const [label, value] of requiredCeilings) {
        if (!containsNumberInMarkdown(md, value)) {
          errors.push(`docs/BUDGETS.md is out of sync with docs/budgets.json (${label}=${value})`);
        }
      }
    }
  }

  return {
    ok: errors.length === 0,
    errors,
    wasm: { ...wasmStats, ...wasmBudget },
    webDistExternalFontFree: { ...distStats, ...distBudget },
    fontFiles,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  const result = checkPayloadBudgets();
  console.log(
    [
      '[budgets] Payload size verification:',
      `  WASM raw          : ${result.wasm.rawBytes.toLocaleString('en-US')} B (<= ${result.wasm.rawBytesCeiling.toLocaleString('en-US')} B)`,
      `  WASM gzip-9       : ${result.wasm.gzipBytes.toLocaleString('en-US')} B (<= ${result.wasm.gzipBytesCeiling.toLocaleString('en-US')} B)`,
      `  web/dist* raw     : ${result.webDistExternalFontFree.rawBytes.toLocaleString('en-US')} B (<= ${result.webDistExternalFontFree.rawBytesCeiling.toLocaleString('en-US')} B, ${result.webDistExternalFontFree.fileCount} files)`,
      `  web/dist* gzip-9  : ${result.webDistExternalFontFree.gzipBytes.toLocaleString('en-US')} B (<= ${result.webDistExternalFontFree.gzipBytesCeiling.toLocaleString('en-US')} B)`,
      `  external fonts    : ${result.fontFiles.join(', ')}`,
      '  * excludes web/dist/fonts/**',
    ].join('\n'),
  );
  if (!result.ok) {
    for (const err of result.errors) {
      console.error(`error: ${err}`);
    }
    process.exit(1);
  }
}
