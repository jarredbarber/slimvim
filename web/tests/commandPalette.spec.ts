import fs from 'node:fs';
import path from 'node:path';
import { test, expect } from '@playwright/test';
import { startDaemon } from './helpers';

test('Which-Key (<Space>), Command Palette (<C-k> / :Commands), <C-s> scratch :w prefill, and Settings floating opacity status', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({
    fileName: 'note.txt',
    initialContent: 'alpha beta\ngamma delta\n',
  });

  try {
    await page.setViewportSize({ width: 1100, height: 740 });
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith('note.txt'));
    });

    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    await page.locator('#editor-canvas').click({ position: { x: 20, y: 20 } });
    await page.waitForFunction(() => window.__slimvim?.statusLineText().includes('Ln 1, Col 1'));

    // 1. Pressing Space in Normal mode opens `which_key.overlay` with leader bindings,
    //    and Escape dismisses it cleanly without moving the cursor.
    await page.keyboard.press(' ');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'which_key.overlay');
    const leaderOverlay = await page.evaluate(() => window.__slimvim!.activeOverlay()!);
    expect(leaderOverlay.items.some((i) => i.label.includes('Open File Browser'))).toBe(true);
    expect(leaderOverlay.items.some((i) => i.label.includes('+Picker'))).toBe(true);

    // Narrow to `f` prefix to verify `Find Files` appears, then Escape cancels without moving cursor
    await page.keyboard.press('f');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov &&
          ov.id === 'which_key.overlay' &&
          ov.items.some((i) => i.label.includes('Find Files')),
      );
    });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).toContain('Ln 1, Col 1');

    // 2. Pressing Control+k opens `command_palette.overlay`, typing "Toggle Touch" filters down
    //    to `view.toggle_touch`, and Enter toggles viewKind webgl2 -> dom-touch (and back via Control+k).
    await page.keyboard.press('Control+k');
    await page.waitForFunction(
      () => window.__slimvim?.activeOverlay()?.id === 'command_palette.overlay',
    );
    await page.keyboard.type('Toggle Touch');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov &&
          ov.id === 'command_palette.overlay' &&
          ov.items.length === 1 &&
          ov.items[0]?.id === 'view.toggle_touch',
      );
    });
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.viewKind() === 'dom-touch');
    await expect(page.locator('.dom-touch-surface')).toBeVisible();
    await expect(page.locator('#editor-canvas')).toBeHidden();

    await page.keyboard.press('Control+k');
    const touchPaletteInput = page.locator(
      '.touch-overlay-panel[data-overlay-id="command_palette.overlay"] .touch-overlay-input',
    );
    await expect(touchPaletteInput).toBeVisible();
    await touchPaletteInput.fill('Toggle Touch');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov &&
          ov.id === 'command_palette.overlay' &&
          ov.items.length === 1 &&
          ov.items[0]?.id === 'view.toggle_touch',
      );
    });
    await touchPaletteInput.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.viewKind() === 'webgl2');
    await expect(page.locator('#editor-canvas')).toBeVisible();

    // Verify `:Commands` Ex command opens `command_palette.overlay` and Escape dismisses it
    await page.locator('#editor-canvas').focus();
    await page.keyboard.type(':Commands\n', { delay: 5 });
    await page.waitForFunction(
      () => window.__slimvim?.activeOverlay()?.id === 'command_palette.overlay',
    );
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);

    // 3. Running `:enew`, typing text, pressing Control+s opens `:w ` prefill command line,
    //    and submitting `:w new-note.md` writes to disk and re-anchors the buffer URI.
    await page.keyboard.type(':enew\n', { delay: 5 });
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.startsWith('mem://'));
    await page.keyboard.press('i');
    await page.keyboard.type('hello from scratch');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeMode() === 'normal');

    await page.keyboard.press('Control+s');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov && ov.kind === 'command_line' && ov.prompt === ':' && ov.input === 'w ',
      );
    });
    await page.keyboard.type('new-note.md');
    await page.keyboard.press('Enter');

    const newNotePath = path.join(daemon.workdir, 'new-note.md');
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/new-note.md'));
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    expect(fs.existsSync(newNotePath)).toBe(true);
    expect(fs.readFileSync(newNotePath, 'utf8')).toBe('hello from scratch');

    // 4. Opening Settings (`<Space>,`), adjusting Floating opacity, and closing Settings
    //    leaves `statusMessage()` null (no "Floating opacity: " on the status line).
    await page.keyboard.press(' ');
    await page.keyboard.press(',');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay()?.id === 'settings.overlay');

    await page.keyboard.press('j');
    await page.keyboard.press('j');
    await page.keyboard.press('j');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(ov && ov.items[ov.selected_index]?.id === 'floating_opacity');
    });
    await page.keyboard.press('h');
    await page.waitForFunction(() => window.__slimvim?.uiSettings().floating_opacity === 0.85);
    await page.keyboard.press('q');
    await page.waitForFunction(() => window.__slimvim?.activeOverlay() === null);

    expect(await page.evaluate(() => window.__slimvim!.statusMessage())).toBeNull();
    expect(await page.evaluate(() => window.__slimvim!.statusLineText())).not.toContain(
      'Floating opacity',
    );

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
