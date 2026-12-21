import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import {
  REPO_ROOT,
  sampleCanvasUniqueColors,
  startDaemon,
  waitForAnimationFrames,
} from './helpers';

interface BudgetManifest {
  swiftshader: {
    iterations: number;
    warmupIterations: number;
    documentLines: number;
    keystrokeCommit: {
      p50MsCeiling: number;
      p95MsCeiling: number;
    };
    framePrepare: {
      p50MsCeiling: number;
      p95MsCeiling: number;
    };
  };
}

function loadBudgetManifest(): BudgetManifest {
  const raw = fs.readFileSync(path.join(REPO_ROOT, 'docs', 'budgets.json'), 'utf8');
  return JSON.parse(raw) as BudgetManifest;
}

function percentileNearestRank(sorted: number[], fraction: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(fraction * sorted.length) - 1));
  return sorted[idx];
}

function summarizeDurations(samples: number[]): {
  count: number;
  minMs: number;
  p50Ms: number;
  p95Ms: number;
  maxMs: number;
} {
  const sorted = [...samples].sort((a, b) => a - b);
  return {
    count: sorted.length,
    minMs: sorted[0] ?? 0,
    p50Ms: percentileNearestRank(sorted, 0.5),
    p95Ms: percentileNearestRank(sorted, 0.95),
    maxMs: sorted[sorted.length - 1] ?? 0,
  };
}

function buildBenchRustSource(lineCount: number): string {
  const lines: string[] = [];
  for (let i = 0; i < lineCount; i += 1) {
    if (i % 5 === 0) {
      lines.push(`// Section ${i}: Tree-sitter syntax highlight benchmark fixture`);
    } else if (i % 5 === 1) {
      lines.push(`pub fn compute_${i}(input: &str, count: usize) -> String {`);
    } else if (i % 5 === 2) {
      lines.push(`    let tag = "item_${i}";`);
    } else if (i % 5 === 3) {
      lines.push(`    format!("{tag}:{input}:{}", count + ${i})`);
    } else {
      lines.push('}');
    }
  }
  return `${lines.join('\n')}\n`;
}

function keyNameForChar(ch: string): string {
  if (ch === '\n') return 'Enter';
  if (ch === ' ') return 'Space';
  return ch;
}

test('SwiftShader performance budget: keystroke-to-commit and RenderFrame prepare p50/p95 on 2000-line Rust buffer', async ({
  page,
}, testInfo) => {
  const manifest = loadBudgetManifest();
  const { iterations, warmupIterations, documentLines, keystrokeCommit, framePrepare } =
    manifest.swiftshader;
  expect(iterations).toBeGreaterThanOrEqual(50);

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const rustContent = buildBenchRustSource(documentLines);
  const daemon = await startDaemon({
    fileName: 'bench.rs',
    initialContent: rustContent,
  });

  try {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('bench.rs'));
    });
    await page.waitForFunction(() => window.__slimvim?.getRowText(0).includes('Section 0'));
    await page.waitForFunction(() => (window.__slimvim?.sampleVisibleGlyphColors().length ?? 0) >= 4);

    // Focus canvas and enter Insert mode
    await page.locator('#editor-canvas').click({ position: { x: 20, y: 20 } });
    await page.keyboard.press('i');
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'insert');

    // Warm-up keystrokes + RenderFrame prepares
    const warmupLine = 'let warm = 0;\n';
    for (let i = 0; i < warmupIterations; i += 1) {
      await page.keyboard.press(keyNameForChar(warmupLine[i % warmupLine.length]));
    }
    await page.evaluate((n) => {
      for (let i = 0; i < n; i += 1) {
        window.__slimvim!.prepareRenderFrame();
      }
    }, warmupIterations);

    // Measure N >= 50 real keystroke-to-commit durations in Insert mode
    const editPayload = 'let bench_val = 42; // edit\nlet next_val = 99; // highlight\n';
    expect(editPayload.length).toBeGreaterThanOrEqual(iterations);
    const keySamples: number[] = [];
    for (let i = 0; i < iterations; i += 1) {
      const ch = editPayload[i];
      await page.keyboard.press(keyNameForChar(ch));
      const ms = await page.evaluate(() => window.__slimvim!.lastKeyCommitMs());
      keySamples.push(ms);
    }

    const expectedPrefix = editPayload.slice(0, iterations);
    const activeText = await page.evaluate(() => window.__slimvim!.activeText());
    expect(activeText).toContain(expectedPrefix);
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);

    // Return to Normal mode and measure N >= 50 RenderFrame prepare cycles across syntax-highlighted lines
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'normal');

    const frameSamples = await page.evaluate((n) => {
      const s = window.__slimvim!;
      const moveDown = JSON.stringify({
        KeyChord: {
          key: { Char: 'j' },
          modifiers: { ctrl: false, alt: false, shift: false, meta: false },
        },
      });
      const durations: number[] = [];
      for (let i = 0; i < n; i += 1) {
        s.applyEditIntent(moveDown);
        const res = s.prepareRenderFrame();
        if (res.bgFloats <= 0 || res.glyphFloats <= 0) {
          throw new Error(`Unexpected empty RenderFrame buffers: ${JSON.stringify(res)}`);
        }
        durations.push(res.prepareMs);
      }
      return durations;
    }, iterations);

    const keyStats = summarizeDurations(keySamples);
    const frameStats = summarizeDurations(frameSamples);

    console.log(
      [
        '',
        `[budgets] SwiftShader benchmark (lines=${documentLines}, warmup=${warmupIterations}, N=${iterations})`,
        `  keystroke-to-commit : min=${keyStats.minMs.toFixed(3)}ms  p50=${keyStats.p50Ms.toFixed(3)}ms (<= ${keystrokeCommit.p50MsCeiling}ms)  p95=${keyStats.p95Ms.toFixed(3)}ms (<= ${keystrokeCommit.p95MsCeiling}ms)  max=${keyStats.maxMs.toFixed(3)}ms`,
        `  RenderFrame prepare : min=${frameStats.minMs.toFixed(3)}ms  p50=${frameStats.p50Ms.toFixed(3)}ms (<= ${framePrepare.p50MsCeiling}ms)  p95=${frameStats.p95Ms.toFixed(3)}ms (<= ${framePrepare.p95MsCeiling}ms)  max=${frameStats.maxMs.toFixed(3)}ms`,
      ].join('\n'),
    );

    const report = {
      documentLines,
      warmupIterations,
      iterations,
      keystrokeCommit: { ...keyStats, ceiling: keystrokeCommit },
      framePrepare: { ...frameStats, ceiling: framePrepare },
    };

    const breached =
      keyStats.p50Ms > keystrokeCommit.p50MsCeiling ||
      keyStats.p95Ms > keystrokeCommit.p95MsCeiling ||
      frameStats.p50Ms > framePrepare.p50MsCeiling ||
      frameStats.p95Ms > framePrepare.p95MsCeiling;

    if (breached) {
      fs.writeFileSync(
        testInfo.outputPath('budget-report.json'),
        `${JSON.stringify(report, null, 2)}\n`,
        'utf8',
      );
    }

    expect(keyStats.p50Ms, 'keystroke-to-commit p50 exceeded ceiling').toBeLessThanOrEqual(
      keystrokeCommit.p50MsCeiling,
    );
    expect(keyStats.p95Ms, 'keystroke-to-commit p95 exceeded ceiling').toBeLessThanOrEqual(
      keystrokeCommit.p95MsCeiling,
    );
    expect(frameStats.p50Ms, 'RenderFrame prepare p50 exceeded ceiling').toBeLessThanOrEqual(
      framePrepare.p50MsCeiling,
    );
    expect(frameStats.p95Ms, 'RenderFrame prepare p95 exceeded ceiling').toBeLessThanOrEqual(
      framePrepare.p95MsCeiling,
    );

    // Verify final WebGL2 draw under SwiftShader has zero GL/console/page errors
    await waitForAnimationFrames(page, 2);
    const glSample = await sampleCanvasUniqueColors(page, { width: 500, height: 300 });
    expect(glSample.glError).toBe(0);
    expect(glSample.uniqueColors).toBeGreaterThanOrEqual(4);
    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
