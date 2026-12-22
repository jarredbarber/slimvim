import fs from 'node:fs';
import path from 'node:path';
import { test, expect, devices } from '@playwright/test';
import { startDaemon } from './helpers';

test('Desktop WebGL2 file browser (<Space>e), filter, mouse click/scroll, create/rename/delete, and split', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({
    fileName: 'alpha.txt',
    initialContent: 'alpha content\n',
  });

  try {
    fs.writeFileSync(path.join(daemon.workdir, 'beta.txt'), 'beta content\n', 'utf8');
    fs.mkdirSync(path.join(daemon.workdir, 'sub'));
    fs.writeFileSync(path.join(daemon.workdir, 'sub', 'nested.txt'), 'nested content\n', 'utf8');

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('/alpha.txt'));
    });

    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    // Focus canvas and open file browser via `<Space> e`
    await page.locator('#editor-canvas').click({ position: { x: 20, y: 20 } });
    await page.keyboard.press(' ');
    await page.keyboard.press('e');

    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(ov && ov.id === 'file_browser.overlay' && ov.items.length === 3);
    });

    // WebGL2View must NOT render duplicate DOM overlay boxes for file_browser
    await expect(page.locator('#lsp-overlay')).toBeHidden();

    const initialOverlay = await page.evaluate(() => window.__slimvim!.activeOverlay()!);
    expect(initialOverlay.items.map((i) => i.label)).toEqual(['sub/', 'alpha.txt', 'beta.txt']);
    expect(initialOverlay.items.map((i) => i.detail)).toEqual(['dir', '14 B', '13 B']);

    // Live filter `/` and `<Esc>` to clear filter
    await page.keyboard.press('/');
    await page.keyboard.type('beta');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(ov && ov.input === 'beta' && ov.items.length === 1);
    });
    expect(await page.evaluate(() => window.__slimvim!.activeOverlay()!.items[0].label)).toBe('beta.txt');

    await page.keyboard.press('Escape');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(ov && ov.input === '' && ov.items.length === 3);
    });

    // Mouse wheel scroll moves selection down & up (stepPx = 24)
    const box = (await page.locator('#editor-canvas').boundingBox())!;
    await page.mouse.move(box.x + box.width * 0.5, box.y + box.height * 0.4);
    await page.mouse.wheel(0, 24);
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.selected_index === 1);
    await page.mouse.wheel(0, -24);
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.selected_index === 0);

    // Click row 0 (`sub/`) inside the WebGL2 overlay box to enter subdirectory
    const clickTarget = await page.evaluate(() => {
      const canvas = document.getElementById('editor-canvas') as HTMLCanvasElement;
      const rect = canvas.getBoundingClientRect();
      const s = window.__slimvim!;
      const cols = s.cols();
      const rows = s.rows();
      const cw = s.cellWidth();
      const ch = s.cellHeight();
      const dprX = canvas.width / rect.width;
      const dprY = canvas.height / rect.height;
      const maxCols = Math.max(12, cols - 2);
      const boxCols = Math.min(maxCols, Math.max(Math.min(24, maxCols), Math.floor((cols * 7) / 10)));
      const maxItems = Math.max(1, Math.min(10, rows - 5));
      const visItems = Math.min(maxItems, Math.max(1, s.activeOverlay()!.items.length));
      const boxW = Math.min(boxCols * cw, canvas.width);
      const boxH = Math.min((2 + visItems) * ch, canvas.height);
      const boxX = Math.floor(Math.max(0, (canvas.width - boxW) * 0.5));
      const boxY = Math.floor(Math.max(0, (canvas.height - boxH) * 0.35));
      return {
        x: rect.left + (boxX + boxW * 0.5) / dprX,
        y: rect.top + (boxY + 2.5 * ch) / dprY,
      };
    });
    await page.mouse.click(clickTarget.x, clickTarget.y);
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(ov && ov.items.some((i) => i.label === '../') && ov.items.some((i) => i.label === 'nested.txt'));
    });

    // Navigate down to `nested.txt` and open with Enter
    await page.keyboard.press('j');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/sub/nested.txt'));
    expect(await page.evaluate(() => window.__slimvim!.activeOverlay())).toBeNull();

    // Reopen, create new file via `a`, verify opened & created on disk
    await page.keyboard.press(' ');
    await page.keyboard.press('e');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'file_browser.overlay');

    await page.keyboard.press('a');
    await page.keyboard.type('created.txt');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/created.txt'));
    expect(fs.existsSync(path.join(daemon.workdir, 'created.txt'))).toBe(true);

    // Reopen, rename `created.txt` -> `renamed.txt`
    await page.keyboard.press(' ');
    await page.keyboard.press('e');
    await page.waitForFunction(() =>
      Boolean(window.__slimvim?.activeOverlay()?.items.some((i) => i.label === 'created.txt')),
    );
    await page.keyboard.press('/');
    await page.keyboard.type('created');
    await page.keyboard.press('Escape');
    await page.keyboard.press('j');
    // Select `created.txt` cleanly using filter + Enter? No, select via index or j loop:
    const createdIdx = await page.evaluate(() =>
      window.__slimvim!.activeOverlay()!.items.findIndex((i) => i.label === 'created.txt'),
    );
    await page.evaluate((idx) => window.__slimvim!.dispatchCommand('file_browser.select_index', [String(idx)]), createdIdx);
    await page.keyboard.press('r');
    for (let i = 0; i < 'created.txt'.length; i += 1) {
      await page.keyboard.press('Backspace');
    }
    await page.keyboard.type('renamed.txt');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() =>
      Boolean(window.__slimvim?.activeOverlay()?.items.some((i) => i.label === 'renamed.txt')),
    );
    expect(fs.existsSync(path.join(daemon.workdir, 'renamed.txt'))).toBe(true);
    expect(fs.existsSync(path.join(daemon.workdir, 'created.txt'))).toBe(false);

    // Delete `renamed.txt` via `d` -> `y`
    const renamedIdx = await page.evaluate(() =>
      window.__slimvim!.activeOverlay()!.items.findIndex((i) => i.label === 'renamed.txt'),
    );
    await page.evaluate((idx) => window.__slimvim!.dispatchCommand('file_browser.select_index', [String(idx)]), renamedIdx);
    await page.keyboard.press('d');
    await page.keyboard.press('y');
    await page.waitForFunction(() =>
      Boolean(
        window.__slimvim?.activeOverlay() &&
          !window.__slimvim.activeOverlay()!.items.some((i) => i.label === 'renamed.txt'),
      ),
    );
    expect(fs.existsSync(path.join(daemon.workdir, 'renamed.txt'))).toBe(false);

    // Vertical split `beta.txt` via `v`
    const betaIdx = await page.evaluate(() =>
      window.__slimvim!.activeOverlay()!.items.findIndex((i) => i.label === 'beta.txt'),
    );
    await page.evaluate((idx) => window.__slimvim!.dispatchCommand('file_browser.select_index', [String(idx)]), betaIdx);
    await page.keyboard.press('v');
    await page.waitForFunction(() => window.__slimvim?.viewCount() === 2);
    expect(await page.evaluate(() => window.__slimvim!.activeUri())).toMatch(/\/beta\.txt$/);

    // Reopen and click outside overlay box to dismiss
    await page.keyboard.press(' ');
    await page.keyboard.press('e');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'file_browser.overlay');
    await page.locator('#editor-canvas').click({ position: { x: 4, y: 4 } });
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('DomTouchView renders touch-friendly floating file browser with filter, browse, create, rename, delete, and open', async ({
  browser,
}) => {
  const daemon = await startDaemon({
    fileName: 'alpha.txt',
    initialContent: 'alpha touch\n',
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
    fs.writeFileSync(path.join(daemon.workdir, 'beta.txt'), 'beta touch\n', 'utf8');
    fs.mkdirSync(path.join(daemon.workdir, 'sub'));
    fs.writeFileSync(path.join(daemon.workdir, 'sub', 'nested.txt'), 'nested touch\n', 'utf8');

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&view=touch`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('/alpha.txt'),
      );
    });

    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    // Open touch file browser via `file_browser.toggle`
    await page.evaluate(() => window.__slimvim!.dispatchCommand('file_browser.toggle'));
    const touchOverlay = page.locator('#lsp-overlay');
    await expect(touchOverlay).toBeVisible();
    await expect(touchOverlay).toHaveClass(/lsp-overlay--touch/);
    await expect(touchOverlay.locator('.touch-overlay-item')).toHaveCount(3);

    // Filter using touch filter input
    const filterInput = touchOverlay.locator('.touch-overlay-input');
    await filterInput.fill('beta');
    await expect(touchOverlay.locator('.touch-overlay-item')).toHaveCount(1);
    await expect(touchOverlay.locator('.touch-overlay-item')).toContainText('beta.txt');
    await filterInput.fill('');
    await expect(touchOverlay.locator('.touch-overlay-item')).toHaveCount(3);

    // Navigate into `sub/` and back up via `Up ..`
    await touchOverlay.locator('.touch-overlay-item[data-item-label="sub/"] .touch-overlay-item-main').click();
    await expect(touchOverlay.locator('.touch-overlay-item[data-item-label="../"]')).toBeVisible();
    await expect(touchOverlay.locator('.touch-overlay-item[data-item-label="nested.txt"]')).toBeVisible();
    await touchOverlay.locator('[data-fb-action="up"]').click();
    await expect(touchOverlay.locator('.touch-overlay-item[data-item-label="alpha.txt"]')).toBeVisible();

    // Create `mobile.txt` via touch New button
    await touchOverlay.locator('[data-fb-action="create"]').click();
    await touchOverlay.locator('.touch-overlay-input').fill('mobile.txt');
    await touchOverlay.locator('[data-fb-action="confirm"]').click();
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/mobile.txt'));
    await expect(touchOverlay).toBeHidden();
    expect(fs.existsSync(path.join(daemon.workdir, 'mobile.txt'))).toBe(true);

    // Reopen, rename `mobile.txt` -> `mobile2.txt` via row Ren button
    await page.evaluate(() => window.__slimvim!.dispatchCommand('file_browser.toggle'));
    await expect(touchOverlay).toBeVisible();
    await touchOverlay.locator('.touch-overlay-item[data-item-label="mobile.txt"] [data-row-action="rename"]').click();
    await touchOverlay.locator('.touch-overlay-input').fill('mobile2.txt');
    await touchOverlay.locator('[data-fb-action="confirm"]').click();
    await expect(touchOverlay.locator('.touch-overlay-item[data-item-label="mobile2.txt"]')).toBeVisible();
    expect(fs.existsSync(path.join(daemon.workdir, 'mobile2.txt'))).toBe(true);

    // Delete `mobile2.txt` via row Del button + Confirm Delete
    await touchOverlay.locator('.touch-overlay-item[data-item-label="mobile2.txt"] [data-row-action="delete"]').click();
    await expect(touchOverlay.locator('.touch-overlay-confirm-msg')).toContainText('delete mobile2.txt?');
    await touchOverlay.locator('[data-fb-action="confirm"]').click();
    await expect(touchOverlay.locator('.touch-overlay-item[data-item-label="mobile2.txt"]')).toHaveCount(0);
    expect(fs.existsSync(path.join(daemon.workdir, 'mobile2.txt'))).toBe(false);

    // Open `beta.txt` by tapping row
    await touchOverlay.locator('.touch-overlay-item[data-item-label="beta.txt"] .touch-overlay-item-main').click();
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/beta.txt'));
    await expect(touchOverlay).toBeHidden();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await daemon.stop();
  }
});
