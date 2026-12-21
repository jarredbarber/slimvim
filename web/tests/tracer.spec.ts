import fs from 'node:fs';
import { test, expect } from '@playwright/test';
import { encodeKeyboardEventToIntent } from '../src/input/keyEncode';
import { WebGL2View } from '../src/renderer/webgl2';
import type { SlimVimEditor } from '../src/wasm-pkg/slimvim_wasm';
import { sampleCanvasUniqueColors, startDaemon, waitForAnimationFrames } from './helpers';

test('encodeKeyboardEventToIntent maps keys and skips composing events', () => {
  expect(
    encodeKeyboardEventToIntent({
      key: 'a',
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      metaKey: false,
    }),
  ).toEqual({
    KeyChord: {
      key: { Char: 'a' },
      modifiers: { ctrl: false, alt: false, shift: false, meta: false },
    },
  });

  expect(
    encodeKeyboardEventToIntent({
      key: 'Enter',
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      metaKey: false,
    }),
  ).toEqual({
    KeyChord: {
      key: 'Enter',
      modifiers: { ctrl: false, alt: false, shift: false, meta: false },
    },
  });

  expect(
    encodeKeyboardEventToIntent({
      key: 'a',
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      metaKey: false,
      isComposing: true,
    }),
  ).toBeNull();

  expect(
    encodeKeyboardEventToIntent({
      key: 'Dead',
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      metaKey: false,
    }),
  ).toBeNull();

  expect(
    encodeKeyboardEventToIntent({
      key: 'Shift',
      ctrlKey: false,
      altKey: false,
      shiftKey: true,
      metaKey: false,
    }),
  ).toBeNull();
});

test('WebGL2View builds fresh TypedArray views over memory.buffer across layers and memory.grow()', () => {
  const memory = new WebAssembly.Memory({ initial: 1, maximum: 8 });
  const uploadedPayloads: Array<{ kind: 'atlas' | 'vbo'; bytes: Uint8Array }> = [];
  const scissorCalls: Array<[number, number, number, number]> = [];

  const mockGl = {
    VERTEX_SHADER: 0x8b31,
    FRAGMENT_SHADER: 0x8b30,
    COMPILE_STATUS: 0x8b81,
    LINK_STATUS: 0x8b82,
    ARRAY_BUFFER: 0x8892,
    STATIC_DRAW: 0x88e4,
    DYNAMIC_DRAW: 0x88e8,
    FLOAT: 0x1406,
    TEXTURE_2D: 0x0de1,
    TEXTURE0: 0x84c0,
    TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2800,
    TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803,
    NEAREST: 0x2600,
    CLAMP_TO_EDGE: 0x812f,
    BLEND: 0x0be2,
    SRC_ALPHA: 0x0302,
    ONE_MINUS_SRC_ALPHA: 0x0303,
    FRAMEBUFFER: 0x8d40,
    SCISSOR_TEST: 0x0c11,
    COLOR_BUFFER_BIT: 0x4000,
    UNPACK_ALIGNMENT: 0x0cf5,
    R8: 0x8229,
    RED: 0x1903,
    UNSIGNED_BYTE: 0x1401,
    TRIANGLE_STRIP: 0x0005,
    createShader: () => ({}),
    shaderSource: () => {},
    compileShader: () => {},
    getShaderParameter: () => true,
    deleteShader: () => {},
    createProgram: () => ({}),
    attachShader: () => {},
    linkProgram: () => {},
    getProgramParameter: () => true,
    deleteProgram: () => {},
    getUniformLocation: () => ({}),
    createBuffer: () => ({}),
    deleteBuffer: () => {},
    createVertexArray: () => ({}),
    deleteVertexArray: () => {},
    bindVertexArray: () => {},
    bindBuffer: () => {},
    enableVertexAttribArray: () => {},
    vertexAttribPointer: () => {},
    vertexAttribDivisor: () => {},
    bufferData: () => {},
    bufferSubData: (_target: number, _offset: number, data: ArrayBufferView) => {
      uploadedPayloads.push({
        kind: 'vbo',
        bytes: new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice(),
      });
    },
    createTexture: () => ({}),
    deleteTexture: () => {},
    activeTexture: () => {},
    bindTexture: () => {},
    texParameteri: () => {},
    pixelStorei: () => {},
    texImage2D: (
      _t: number,
      _l: number,
      _i: number,
      _w: number,
      _h: number,
      _b: number,
      _f: number,
      _ty: number,
      data: Uint8Array,
    ) => {
      uploadedPayloads.push({ kind: 'atlas', bytes: data.slice() });
    },
    texSubImage2D: () => {},
    enable: () => {},
    disable: () => {},
    blendFunc: () => {},
    bindFramebuffer: () => {},
    viewport: () => {},
    clearColor: () => {},
    clear: () => {},
    scissor: (x: number, y: number, w: number, h: number) => {
      scissorCalls.push([x, y, w, h]);
    },
    useProgram: () => {},
    uniform2f: () => {},
    uniform1f: () => {},
    uniform1i: () => {},
    drawArraysInstanced: () => {},
  } as unknown as WebGL2RenderingContext;

  const mockCanvas = {
    width: 800,
    height: 600,
    getContext: (kind: string) => (kind === 'webgl2' ? mockGl : null),
  } as unknown as HTMLCanvasElement;

  const view = new WebGL2View(mockCanvas, memory);

  // Write initial float data at offset 0 and atlas byte at offset 128
  let atlasDirty = true;
  new Float32Array(memory.buffer, 0, 8).set([1, 2, 3, 4, 0.5, 0.5, 0.5, 1.0]);
  new Uint8Array(memory.buffer, 128, 4).set([11, 22, 33, 44]);

  const mockEditor = {
    atlas_dirty: () => atlasDirty,
    atlas_needs_full_upload: () => true,
    atlas_width: () => 2,
    atlas_height: () => 2,
    atlas_ptr: () => 128,
    atlas_len: () => 4,
    atlas_dirty_y_min: () => 0,
    atlas_dirty_y_max: () => 2,
    clear_atlas_dirty: () => {
      atlasDirty = false;
    },
    default_bg_r: () => 0.1,
    default_bg_g: () => 0.1,
    default_bg_b: () => 0.1,
    clip_x: () => 0,
    clip_y: () => 0,
    clip_w: () => 800,
    clip_h: () => 600,
    layer_count: () => 2,
    layer_kind: (i: number) => (i === 0 ? 1 : 2),
    layer_clip_x: (i: number) => (i === 0 ? 0 : 400),
    layer_clip_y: () => 0,
    layer_clip_w: () => 400,
    layer_clip_h: () => 600,
    layer_bg_start: (i: number) => (i === 0 ? 0 : 1),
    layer_bg_count: () => 1,
    layer_glyph_start: () => 0,
    layer_glyph_count: () => 0,
    layer_primitive_start: () => 0,
    layer_primitive_count: () => 0,
    layer_overlay_start: () => 0,
    layer_overlay_count: () => 0,
    bg_count: () => 2,
    bg_ptr: () => 0,
    bg_len: () => 16,
    glyph_count: () => 0,
    glyph_ptr: () => 0,
    glyph_len: () => 0,
    primitive_count: () => 0,
    primitive_ptr: () => 0,
    primitive_len: () => 0,
    overlay_count: () => 0,
    overlay_ptr: () => 0,
    overlay_len: () => 0,
  } as unknown as SlimVimEditor;

  new Float32Array(memory.buffer, 0, 16).set([
    1, 2, 3, 4, 0.5, 0.5, 0.5, 1.0,
    401, 2, 3, 4, 0.2, 0.3, 0.4, 1.0,
  ]);

  view.render(mockEditor);
  expect(uploadedPayloads).toHaveLength(3);
  expect(scissorCalls).toEqual([
    [0, 0, 400, 600],
    [400, 0, 400, 600],
  ]);

  // Grow WASM memory (detaches the previous memory.buffer!) and mutate new buffer
  memory.grow(2);
  atlasDirty = true;
  new Float32Array(memory.buffer, 0, 16).set([
    9, 8, 7, 6, 1, 0, 0, 1,
    409, 8, 7, 6, 0, 1, 0, 1,
  ]);
  new Uint8Array(memory.buffer, 128, 4).set([99, 88, 77, 66]);

  uploadedPayloads.length = 0;
  view.render(mockEditor);
  expect(uploadedPayloads).toHaveLength(3);
  expect(Array.from(uploadedPayloads[0].bytes)).toEqual([99, 88, 77, 66]);
  const vboFloats = new Float32Array(
    uploadedPayloads[1].bytes.buffer,
    uploadedPayloads[1].bytes.byteOffset,
    8,
  );
  expect(Array.from(vboFloats)).toEqual([9, 8, 7, 6, 1, 0, 0, 1]);
  const vboFloatsLayer2 = new Float32Array(
    uploadedPayloads[2].bytes.buffer,
    uploadedPayloads[2].bytes.byteOffset,
    8,
  );
  expect(Array.from(vboFloatsLayer2)).toEqual([409, 8, 7, 6, 0, 1, 0, 1]);
  view.dispose();
});

test('browser fetches external fonts, connects over WebSocket, edits and saves file:// buffer, survives memory.grow() and resize/DPR', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const fontResponses: Array<{ url: string; status: number }> = [];

  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      consoleErrors.push(msg.text());
    }
  });
  page.on('pageerror', (err) => {
    pageErrors.push(err.message);
  });
  page.on('response', (resp) => {
    if (resp.url().includes('/fonts/')) {
      fontResponses.push({ url: resp.url(), status: resp.status() });
    }
  });

  const daemon = await startDaemon({ initialContent: 'hello world\n' });
  try {
    await page.setViewportSize({ width: 1024, height: 700 });
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    await page.waitForFunction(() => window.__slimvim?.getRowText(0).includes('hello world'));

    // Verify external font files were fetched cleanly (never embedded in WASM)
    expect(fontResponses.some((r) => r.url.endsWith('JetBrainsMono-Regular.ttf') && r.status === 200)).toBe(true);
    const fetchedUrls = await page.evaluate(() => window.__slimvim!.fontUrlsFetched());
    expect(fetchedUrls).toContain('/fonts/JetBrainsMono-Regular.ttf');

    // Verify non-blank WebGL2 output
    const stats = await sampleCanvasUniqueColors(page, { width: 400, height: 200 });
    expect(stats.glError).toBe(0);
    expect(stats.width).toBeGreaterThan(200);
    expect(stats.height).toBeGreaterThan(200);
    expect(stats.bgCount).toBeGreaterThan(0);
    expect(stats.glyphCount).toBeGreaterThan(5);
    expect(stats.overlayCount).toBeGreaterThan(0);
    expect(stats.uniqueColors).toBeGreaterThanOrEqual(2);

    // Focus canvas at line 0, enter Insert mode, type text, return to Normal mode, verify dirty flag + row update
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.keyboard.press('End');
    await page.keyboard.press('Enter');
    await page.keyboard.type('from playwright', { delay: 5 });
    await page.keyboard.press('Escape');

    await page.waitForFunction(() => window.__slimvim?.getRowText(1).includes('from playwright'));
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);

    // Save via Ctrl+S and verify file on disk is updated via slimvim-daemon write_cas
    await page.keyboard.press('Control+s');
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);

    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('hello world\nfrom playwright\n');

    // Trigger WASM memory.grow() and verify rendering + input still work with zero detached buffers
    const grown = await page.evaluate(() => window.__slimvim!.triggerMemoryGrow(4));
    expect(grown.nextBytes).toBeGreaterThan(grown.prevBytes);
    await page.keyboard.press('A');
    await page.keyboard.type('!', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.getRowText(1).includes('from playwright!'));
    const afterGrowStats = await sampleCanvasUniqueColors(page, { width: 400, height: 200 });
    expect(afterGrowStats.glError).toBe(0);
    expect(afterGrowStats.uniqueColors).toBeGreaterThanOrEqual(2);

    // Resize viewport and DPR change, verify grid reflows cleanly
    const beforeDims = await page.evaluate(() => ({
      cols: window.__slimvim!.cols(),
      rows: window.__slimvim!.rows(),
    }));

    await page.evaluate(() => {
      Object.defineProperty(window, 'devicePixelRatio', {
        configurable: true,
        get: () => 2,
      });
    });
    await page.setViewportSize({ width: 600, height: 400 });
    await page.waitForFunction(
      ({ prevCols, prevRows }) => {
        const s = window.__slimvim;
        return Boolean(s && s.cols() !== prevCols && s.rows() !== prevRows);
      },
      { prevCols: beforeDims.cols, prevRows: beforeDims.rows },
    );
    await waitForAnimationFrames(page, 2);

    const afterResizeStats = await sampleCanvasUniqueColors(page, { width: 300, height: 200 });
    expect(afterResizeStats.glError).toBe(0);
    expect(afterResizeStats.uniqueColors).toBeGreaterThanOrEqual(2);
    expect(await page.evaluate(() => window.__slimvim!.getRowText(0))).toContain('hello world');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
