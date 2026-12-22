import fs from 'node:fs';
import path from 'node:path';
import { test, expect, devices } from '@playwright/test';
import { startDaemon, waitForAnimationFrames } from './helpers';

test('Desktop WebGL2 settings panel (<Space>,), live colorscheme/UI/viewport preview, and .slimvim.toml persistence across reload', async ({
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
    '    format!("{prefix}, {name}!")',
    '}',
  ].join('\n') + '\n';

  const daemon = await startDaemon({
    fileName: 'main.rs',
    initialContent: rustContent,
  });

  const sampleCanvasCornerRgb = async (): Promise<[number, number, number]> => {
    return page.evaluate(() => {
      const canvas = document.getElementById('editor-canvas') as HTMLCanvasElement;
      const gl = canvas.getContext('webgl2');
      if (!gl) return [-1, -1, -1];
      const px = new Uint8Array(4);
      gl.readPixels(2, canvas.height - 3, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
      return [px[0], px[1], px[2]];
    });
  };

  try {
    await page.setViewportSize({ width: 1100, height: 740 });
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('main.rs'));
    });

    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    await waitForAnimationFrames(page, 2);
    const initialCornerRgb = await sampleCanvasCornerRgb();
    const initialCellHeight = await page.evaluate(() => window.__slimvim!.cellHeight());

    // Open settings panel via `<Space> ,`
    await page.locator('#editor-canvas').click({ position: { x: 20, y: 20 } });
    await page.keyboard.press(' ');
    await page.keyboard.press(',');

    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'settings.overlay');
    await expect(page.locator('#lsp-overlay')).toBeHidden();

    // Row 0: Colorscheme -> press `l` to cycle to tokyonight-night (and cycle to catppuccin-latte for unmistakable light bg change!)
    await page.keyboard.press('l');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().theme === 'tokyonight-night');
    await waitForAnimationFrames(page, 2);
    const tokyoNightRgb = await sampleCanvasCornerRgb();
    expect(tokyoNightRgb).not.toEqual(initialCornerRgb);

    // Verify glyph colors also reflect tokyonight-night keyword/string colors
    const tokyoGlyphColors = await page.evaluate(() => window.__slimvim!.sampleVisibleGlyphColors());
    expect(tokyoGlyphColors).toContain('#9d7cd8');

    // Before saving `.slimvim.toml`, verify localStorage persists across multiple reloads when daemon has no config override
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('main.rs'));
    });
    await page.waitForFunction(() => window.__slimvim?.uiSettings().theme === 'tokyonight-night');
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('main.rs'));
    });
    await page.waitForFunction(() => window.__slimvim?.uiSettings().theme === 'tokyonight-night');

    // Reopen settings panel via `<Space> ,`
    await page.locator('#editor-canvas').click({ position: { x: 20, y: 20 } });
    await page.keyboard.press(' ');
    await page.keyboard.press(',');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'settings.overlay');

    // Row 1: Font size (`j`, `l` -> 15)
    await page.keyboard.press('j');
    await page.keyboard.press('l');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().font_size === 15);
    await waitForAnimationFrames(page, 2);
    const biggerCellHeight = await page.evaluate(() => window.__slimvim!.cellHeight());
    expect(biggerCellHeight).toBeGreaterThan(initialCellHeight);

    // Row 2: Line height (`j`, `l` -> 1.30)
    await page.keyboard.press('j');
    await page.keyboard.press('l');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().line_height === 1.3);

    // Row 3: Floating opacity (`j`, `h` -> 0.85)
    await page.keyboard.press('j');
    await page.keyboard.press('h');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().floating_opacity === 0.85);

    // Row 4: Backdrop blur (`j`, `Enter` -> false)
    await page.keyboard.press('j');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().backdrop_blur === false);

    // Row 5: Soft wrap (`j`, `Enter` -> true)
    await page.keyboard.press('j');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().soft_wrap === true);
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('[WRAP]');

    // Row 6: Scrolloff (`j`, `l` -> 1)
    await page.keyboard.press('j');
    await page.keyboard.press('l');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().scrolloff === 1);

    // Row 7: Relative number (`j`, `Enter` -> true)
    await page.keyboard.press('j');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().relativenumber === true);

    // Save `.slimvim.toml` via `s`
    const tomlPath = path.join(daemon.workdir, '.slimvim.toml');
    expect(fs.existsSync(tomlPath)).toBe(false);
    await page.keyboard.press('s');
    await page.waitForFunction(() =>
      window.__slimvim?.statusMessage()?.includes('Settings saved to .slimvim.toml'),
    );
    expect(fs.existsSync(tomlPath)).toBe(true);
    const savedToml = fs.readFileSync(tomlPath, 'utf8');
    expect(savedToml).toContain('tokyonight-night');
    expect(savedToml).toContain('font_size = 15');
    expect(savedToml).toContain('soft_wrap = true');
    expect(savedToml).toContain('relativenumber = true');

    // Close overlay via `q`, then verify `settings.toggle` toggles open/close
    await page.keyboard.press('q');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);
    await page.evaluate(() => window.__slimvim!.dispatchCommand('settings.toggle'));
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'settings.overlay');
    await page.evaluate(() => window.__slimvim!.dispatchCommand('settings.toggle'));
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);

    // Clear localStorage to prove persistence comes from `.slimvim.toml` via daemon across reload
    await page.evaluate(() => window.localStorage.clear());
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('main.rs'));
    });
    await page.waitForFunction(() => window.__slimvim?.uiSettings().theme === 'tokyonight-night');
    const reloaded = await page.evaluate(() => window.__slimvim!.uiSettings());
    expect(reloaded).toEqual({
      theme: 'tokyonight-night',
      font_size: 15,
      line_height: 1.3,
      floating_opacity: 0.85,
      backdrop_blur: false,
      soft_wrap: true,
      scrolloff: 1,
      relativenumber: true,
    });

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('DomTouchView settings panel renders touch controls, updates live, and saves .slimvim.toml', async ({
  browser,
}) => {
  const daemon = await startDaemon({
    fileName: 'touch.txt',
    initialContent: 'alpha\nbeta\ngamma\n',
  });
  const context = await browser.newContext({
    ...devices['Pixel 7'],
  });
  const page = await context.newPage();

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  try {
    await page.goto(`${daemon.url}/?view=touch&file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.viewKind() === 'dom-touch');
    });

    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    await page.evaluate(() => window.__slimvim!.dispatchCommand('settings.toggle'));
    const panel = page.locator('.touch-overlay-panel[data-overlay-id="settings.overlay"]');
    await expect(panel).toBeVisible();

    // Tap `+` on colorscheme -> switches CSS theme vars live
    await panel.locator('button[data-setting-id="colorscheme"][data-settings-step="inc"]').click();
    await page.waitForFunction(() => window.__slimvim?.uiSettings().theme === 'tokyonight-night');
    const bgVar = await page.evaluate(() =>
      getComputedStyle(document.getElementById('dom-touch-root')!)
        .getPropertyValue('--slimvim-bg')
        .trim(),
    );
    expect(bgVar).toBe('#1a1b26');

    // Tap `+` on font_size -> updates DomTouchView surface font-size live
    await panel.locator('button[data-setting-id="font_size"][data-settings-step="inc"]').click();
    await page.waitForFunction(() => window.__slimvim?.uiSettings().font_size === 15);
    const surfaceFont = await page.evaluate(
      () => (document.querySelector('.dom-touch-surface') as HTMLElement).style.fontSize,
    );
    expect(surfaceFont).toBe('15px');

    // Tap Toggle on soft_wrap
    await panel.locator('button[data-settings-toggle="soft_wrap"]').click();
    await page.waitForFunction(() => window.__slimvim?.uiSettings().soft_wrap === true);

    // Tap Save .slimvim.toml
    await panel.locator('button[data-settings-action="save"]').click();
    await page.waitForFunction(() =>
      window.__slimvim?.statusMessage()?.includes('Settings saved to .slimvim.toml'),
    );
    const savedToml = fs.readFileSync(path.join(daemon.workdir, '.slimvim.toml'), 'utf8');
    expect(savedToml).toContain('tokyonight-night');
    expect(savedToml).toContain('font_size = 15');
    expect(savedToml).toContain('soft_wrap = true');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
