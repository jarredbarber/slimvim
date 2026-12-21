import { spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { Page } from '@playwright/test';

export const REPO_ROOT = path.resolve(import.meta.dirname, '..', '..');
export const DAEMON_BIN = path.join(REPO_ROOT, 'target', 'debug', 'slimvim-daemon');
export const STATIC_DIR = path.join(REPO_ROOT, 'web', 'dist');

export interface DaemonOptions {
  initialContent?: string;
  fileName?: string;
}

export interface DaemonHandle {
  url: string;
  workdir: string;
  targetFile: string;
  stop: () => Promise<void>;
}

export async function startDaemon(options: DaemonOptions = {}): Promise<DaemonHandle> {
  if (!fs.existsSync(DAEMON_BIN)) {
    throw new Error(`Daemon binary not found at ${DAEMON_BIN}; run cargo build -p slimvim-daemon`);
  }
  if (!fs.existsSync(path.join(STATIC_DIR, 'index.html'))) {
    throw new Error(`Frontend dist not found at ${STATIC_DIR}; run npm run build`);
  }

  const workdir = fs.mkdtempSync(path.join(os.tmpdir(), 'slimvim-e2e-'));
  const fileName = options.fileName ?? 'note.txt';
  const targetFile = path.join(workdir, fileName);
  fs.writeFileSync(targetFile, options.initialContent ?? 'hello world\n', 'utf8');

  const child: ChildProcess = spawn(
    DAEMON_BIN,
    [
      '--host',
      '127.0.0.1',
      '--port',
      '0',
      '--workspace',
      workdir,
      '--static-dir',
      STATIC_DIR,
    ],
    {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, RUST_LOG: 'info' },
    },
  );

  const url = await new Promise<string>((resolve, reject) => {
    let logs = '';
    const timer = setTimeout(() => {
      reject(new Error(`Timed out waiting for slimvim-daemon startup. Logs:\n${logs}`));
    }, 10_000);

    const onData = (chunk: Buffer): void => {
      logs += chunk.toString('utf8');
      const match = logs.match(/listening on (http:\/\/127\.0\.0\.1:\d+)/);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    };

    child.stdout?.on('data', onData);
    child.stderr?.on('data', onData);
    child.on('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`slimvim-daemon exited early (${code}). Logs:\n${logs}`));
    });
  });

  return {
    url,
    workdir,
    targetFile,
    stop: async () => {
      child.kill('SIGTERM');
      await new Promise<void>((resolve) => {
        child.once('exit', () => resolve());
        setTimeout(() => {
          child.kill('SIGKILL');
          resolve();
        }, 2000);
      });
      fs.rmSync(workdir, { recursive: true, force: true });
    },
  };
}

export async function waitForAnimationFrames(page: Page, count = 2): Promise<void> {
  await page.evaluate(
    (n) =>
      new Promise<void>((resolve) => {
        const step = (remaining: number) => {
          if (remaining <= 0) {
            resolve();
            return;
          }
          requestAnimationFrame(() => step(remaining - 1));
        };
        step(n);
      }),
    count,
  );
}

export interface CanvasSampleResult {
  width: number;
  height: number;
  glError: number;
  uniqueColors: number;
  glyphCount: number;
  bgCount: number;
  overlayCount: number;
}

export async function sampleCanvasUniqueColors(
  page: Page,
  options: { x?: number; y?: number; width?: number; height?: number; maxColors?: number } = {},
): Promise<CanvasSampleResult> {
  await waitForAnimationFrames(page, 2);
  return page.evaluate((opts) => {
    const canvas = document.getElementById('editor-canvas') as HTMLCanvasElement | null;
    if (!canvas) throw new Error('missing #editor-canvas');
    const gl = canvas.getContext('webgl2');
    if (!gl) throw new Error('missing webgl2 context');

    const x = Math.max(0, Math.min(canvas.width - 1, Math.floor(opts.x ?? 0)));
    const yTop = Math.max(0, Math.min(canvas.height - 1, Math.floor(opts.y ?? 0)));
    const w = Math.max(1, Math.min(canvas.width - x, Math.floor(opts.width ?? 400)));
    const h = Math.max(1, Math.min(canvas.height - yTop, Math.floor(opts.height ?? 200)));
    const yBottom = Math.max(0, canvas.height - (yTop + h));

    const buf = new Uint8Array(w * h * 4);
    gl.readPixels(x, yBottom, w, h, gl.RGBA, gl.UNSIGNED_BYTE, buf);

    const uniqueColors = new Set<string>();
    const maxColors = opts.maxColors ?? 16;
    for (let i = 0; i < buf.length; i += 4) {
      uniqueColors.add(`${buf[i]},${buf[i + 1]},${buf[i + 2]}`);
      if (uniqueColors.size >= maxColors) break;
    }

    const api = window.__slimvim;
    return {
      width: canvas.width,
      height: canvas.height,
      glError: gl.getError(),
      uniqueColors: uniqueColors.size,
      glyphCount: api?.glyphCount() ?? 0,
      bgCount: api?.bgCount() ?? 0,
      overlayCount: api?.overlayCount() ?? 0,
    };
  }, options);
}
