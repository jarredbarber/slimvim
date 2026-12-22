import fs from 'node:fs';
import path from 'node:path';
import { test, expect } from '@playwright/test';
import { sampleCanvasUniqueColors, startDaemon, waitForAnimationFrames } from './helpers';

test('WebGL2View full desktop UX: Vim typing/operators, splits, pointer/wheel, soft-wrap, syntax colors, decorations, and overlays', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const rustContent = [
    'pub fn greet(name: &str) -> String {',
    '    let prefix = "hello";',
    '    // trailing comment',
    '    format!("{prefix}, {name}!")',
    '}',
    '',
    'pub fn helper_long_line() -> i32 { let very_long_variable_name_for_wrapping = 100 + 200 + 300 + 400; very_long_variable_name_for_wrapping }',
    ...Array.from({ length: 24 }, (_, i) => `pub fn extra_${i}() -> i32 { ${i} }`),
  ].join('\n') + '\n';

  const daemon = await startDaemon({
    fileName: 'main.rs',
    initialContent: rustContent,
  });

  // Add a second file in the workspace for fuzzy picker + :e testing
  const helperFile = path.join(daemon.workdir, 'helper_mod.rs');
  fs.writeFileSync(helperFile, 'pub fn from_helper() -> bool { true }\n', 'utf8');

  try {
    await page.setViewportSize({ width: 1024, height: 700 });
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('main.rs'));
    });
    await page.waitForFunction(() => window.__slimvim?.getRowText(0).includes('pub fn greet'));

    // Compact toolbar + workspace-relative path + external bold/italic fonts
    const toolbarBox = await page.locator('.toolbar').boundingBox();
    expect(toolbarBox).not.toBeNull();
    expect(toolbarBox!.height).toBeLessThanOrEqual(30);
    await expect(page.locator('#file-uri')).toHaveText('main.rs');
    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);
    const fetchedFonts = await page.evaluate(() => window.__slimvim!.fontUrlsFetched());
    expect(fetchedFonts).toContain('/fonts/JetBrainsMono-Bold.ttf');
    expect(fetchedFonts).toContain('/fonts/JetBrainsMono-Italic.ttf');

    // 1. Tree-sitter viewport syntax highlighting produces distinct glyph foreground colors matching ThemeTokens
    const glyphColors = await page.evaluate(() => window.__slimvim!.sampleVisibleGlyphColors());
    expect(glyphColors.length).toBeGreaterThanOrEqual(4);
    // Default ThemeTokens keyword (#c4a7e7), string (#f6c177), comment (#6e6a86)
    expect(glyphColors).toContain('#c4a7e7');
    expect(glyphColors).toContain('#f6c177');
    expect(glyphColors).toContain('#6e6a86');

    const initialRender = await sampleCanvasUniqueColors(page, { width: 500, height: 300 });
    expect(initialRender.glError).toBe(0);
    expect(initialRender.uniqueColors).toBeGreaterThanOrEqual(4);

    // 2. Anchored Diagnostic + Search decorations emit procedural underlines and highlights
    await page.evaluate(() => {
      const uri = window.__slimvim!.activeUri()!;
      window.__slimvim!.setDecorationsJson(
        uri,
        JSON.stringify([
          {
            id: 1,
            namespace: 'lsp',
            kind: 'Diagnostic',
            start_byte: 7,
            end_byte: 12,
            start_bias: 'Left',
            end_bias: 'Right',
            label: 'sample error',
            style_token: 'error',
          },
          {
            id: 2,
            namespace: 'search',
            kind: 'Search',
            start_byte: 50,
            end_byte: 57,
            start_bias: 'Left',
            end_bias: 'Right',
            label: null,
            style_token: null,
          },
        ]),
      );
    });
    expect(await page.evaluate(() => window.__slimvim!.primitiveCount())).toBeGreaterThan(0);

    // 3. Status bar reflects mode, filename, dirty badge, and cursor position; Vim typing + motions/operators
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('NORMAL');
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('main.rs');

    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'insert');
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('INSERT');

    await page.keyboard.type('// inserted line\n', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'normal');
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('[+]');
    expect(await page.evaluate(() => window.__slimvim!.getRowText(0))).toContain('// inserted line');

    // Vim `gg` + `dd` deletes line 0, `u` undoes, `Control+r` redoes
    await page.keyboard.type('ggdd', { delay: 5 });
    await page.waitForFunction(() => !window.__slimvim?.getRowText(0).includes('// inserted line'));
    await page.keyboard.press('u');
    await page.waitForFunction(() => window.__slimvim?.getRowText(0).includes('// inserted line'));
    await page.keyboard.press('Control+r');
    await page.waitForFunction(() => !window.__slimvim?.getRowText(0).includes('// inserted line'));

    // Survive WASM memory.grow()
    const grown = await page.evaluate(() => window.__slimvim!.triggerMemoryGrow(4));
    expect(grown.nextBytes).toBeGreaterThan(grown.prevBytes);
    await waitForAnimationFrames(page, 2);

    // 4. Split panes (:vsp, :sp, pointer click, <C-w> focus switch, wheel scroll) & soft-wrap
    await page.keyboard.type(':vsp', { delay: 5 });
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'command');
    expect(await page.evaluate(() => window.__slimvim?.overlayJson())).toContain(':');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.viewCount() === 2);

    const rightViewId = await page.evaluate(() => window.__slimvim!.activeViewId()!);
    expect(await page.evaluate(() => window.__slimvim!.layerCount())).toBe(3); // 2 Pane + 1 Status

    // Wheel scroll on right pane only moves rightViewId
    const box = await page.locator('#editor-canvas').boundingBox();
    expect(box).not.toBeNull();
    await page.mouse.move(box!.x + box!.width * 0.75, box!.y + box!.height * 0.4);
    await page.mouse.wheel(0, 120);
    await page.waitForFunction(
      (vid) => (window.__slimvim?.viewScrollLine(vid) ?? 0) > 0,
      rightViewId,
    );

    // Pointer click on left pane switches activeViewId while preserving independent scroll
    await page.mouse.click(box!.x + box!.width * 0.25, box!.y + box!.height * 0.2);
    await page.waitForFunction((vid) => window.__slimvim?.activeViewId() !== vid, rightViewId);
    const leftViewId = await page.evaluate(() => window.__slimvim!.activeViewId()!);
    expect(await page.evaluate((vid) => window.__slimvim!.viewScrollLine(vid), leftViewId)).toBe(0);
    expect(
      await page.evaluate((vid) => window.__slimvim!.viewScrollLine(vid), rightViewId),
    ).toBeGreaterThan(0);

    // <C-w> l switches back to rightViewId
    await page.keyboard.press('Control+w');
    await page.keyboard.press('l');
    await page.waitForFunction((vid) => window.__slimvim?.activeViewId() === vid, rightViewId);

    // Soft-wrap toggle (:set wrap)
    await page.keyboard.type(':set wrap\n', { delay: 5 });
    await page.waitForFunction(() => window.__slimvim?.statusLineText().includes('[WRAP]'));
    await page.keyboard.type(':set nowrap\n', { delay: 5 });
    await page.waitForFunction(() => !window.__slimvim?.statusLineText().includes('[WRAP]'));

    // Close split with <C-w> c
    await page.keyboard.press('Control+w');
    await page.keyboard.press('c');
    await page.waitForFunction(() => window.__slimvim?.viewCount() === 1);

    // 5. Search overlay (`/`) jumps cursor to match
    await page.keyboard.type('/helper_long_line\n', { delay: 5 });
    await page.waitForFunction(() => window.__slimvim?.statusLineText().includes('Ln 7, Col 8'));

    // 6. Fuzzy picker overlay (`<C-p>`) opens, lists files, filters, and opens selected file
    await page.keyboard.press('Control+p');
    await page.waitForFunction(() => {
      const raw = window.__slimvim?.overlayJson();
      return Boolean(raw && raw.includes('helper_mod.rs'));
    });
    const hasTranslucentFloat = await page.evaluate(() => {
      const s = window.__slimvim!;
      for (let i = 0; i < s.layerCount(); i += 1) {
        if (s.layerHasBlend(i)) return true;
      }
      return false;
    });
    expect(hasTranslucentFloat).toBe(true);
    await waitForAnimationFrames(page, 2);
    const floatStats = await sampleCanvasUniqueColors(page, { width: 500, height: 300 });
    expect(floatStats.glError).toBe(0);
    await page.keyboard.type('helper_m', { delay: 5 });
    await page.waitForFunction(() => {
      const raw = window.__slimvim?.overlayJson();
      if (!raw) return false;
      const ov = JSON.parse(raw) as { items: Array<{ label: string }> };
      return ov.items.length === 1 && ov.items[0].label.includes('helper_mod.rs');
    });
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('helper_mod.rs'));
    await page.waitForFunction(() => window.__slimvim?.getRowText(0).includes('pub fn from_helper()'));

    const finalStats = await sampleCanvasUniqueColors(page, { width: 500, height: 300 });
    expect(finalStats.glError).toBe(0);
    expect(finalStats.uniqueColors).toBeGreaterThanOrEqual(3);

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
