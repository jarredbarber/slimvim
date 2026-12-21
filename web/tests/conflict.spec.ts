import fs from 'node:fs';
import path from 'node:path';
import { test, expect, type Page } from '@playwright/test';
import { startDaemon } from './helpers';

function attachErrorCollectors(page: Page): { consoleErrors: string[]; pageErrors: string[] } {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      consoleErrors.push(msg.text());
    }
  });
  page.on('pageerror', (err) => {
    pageErrors.push(err.message);
  });
  return { consoleErrors, pageErrors };
}

test('WriteCasConflict opens accessible modal with diff and resolves via Keep Local, Adopt Remote, and Save As (clearing WAL)', async ({
  page,
}) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'alpha\nbeta\n' });
  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    // 1. Edit locally first, then modify disk externally, then save -> WriteCasConflict opens modal
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' local-a', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('alpha local-a'));
    await page.evaluate(() => window.__slimvim!.flushWal());
    fs.writeFileSync(daemon.targetFile, 'alpha\nremote line\n', 'utf8');

    await page.keyboard.press('Control+s');
    const modal = page.locator('#conflict-modal');
    await expect(modal).toBeVisible();
    await expect(modal).toHaveAttribute('role', 'dialog');
    await expect(modal).toHaveAttribute('aria-modal', 'true');
    await expect(page.locator('#app')).toHaveJSProperty('inert', true);
    await expect(modal.locator('.conflict-diff-line--local_only').first()).toContainText('alpha local-a');
    await expect(modal.locator('.conflict-diff-line--remote_only').nth(1)).toContainText('remote line');

    // Keep Local overwrites disk, clears dirty & WAL, and restores #app inert=false
    await modal.locator('[data-conflict-action="keep-local"]').click();
    await expect(modal).toBeHidden();
    await expect(page.locator('#app')).toHaveJSProperty('inert', false);
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    expect(fs.readFileSync(daemon.targetFile, 'utf8')).toBe('alpha local-a\nbeta\n');

    // Reload page -> verify WAL was cleared (no recovery banner)
    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.isConnected() === true);
    await expect(page.locator('#recovery-banner')).toBeHidden();
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('alpha local-a\nbeta\n');

    // 2. Second conflict -> Adopt Remote
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('Home');
    await page.keyboard.press('i');
    await page.keyboard.type('edit2-', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().startsWith('edit2-'));
    await page.evaluate(() => window.__slimvim!.flushWal());
    fs.writeFileSync(daemon.targetFile, 'disk-v2\nbeta\n', 'utf8');

    await page.keyboard.press('Control+s');
    await expect(modal).toBeVisible();
    await modal.locator('[data-conflict-action="adopt-remote"]').click();
    await expect(modal).toBeHidden();
    await page.waitForFunction(
      () => window.__slimvim?.activeText() === 'disk-v2\nbeta\n' && window.__slimvim?.isDirty() === false,
    );

    // Reload page -> verify WAL was cleared on Adopt Remote
    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.isConnected() === true);
    await expect(page.locator('#recovery-banner')).toBeHidden();
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('disk-v2\nbeta\n');

    // 3. Third conflict -> Save As (outside-root rejection, then valid destination)
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('Home');
    await page.keyboard.press('i');
    await page.keyboard.type('saveas-', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().startsWith('saveas-'));
    await page.evaluate(() => window.__slimvim!.flushWal());
    fs.writeFileSync(daemon.targetFile, 'disk-v3\nbeta\n', 'utf8');

    await page.keyboard.press('Control+s');
    await expect(modal).toBeVisible();

    const saveAsInput = modal.locator('#conflict-save-as-input');
    const outsidePath = path.join(path.dirname(daemon.workdir), 'outside-slimvim.txt');
    await saveAsInput.fill(`file://${outsidePath}`);
    await modal.locator('[data-conflict-action="save-as"]').click();
    await expect(modal.locator('.conflict-modal-error')).toBeVisible();
    expect(fs.existsSync(outsidePath)).toBe(false);

    const copyPath = path.join(daemon.workdir, 'note-save-as.txt');
    await saveAsInput.fill(`file://${copyPath}`);
    await modal.locator('[data-conflict-action="save-as"]').click();
    await expect(modal).toBeHidden();

    await page.waitForFunction(
      () =>
        Boolean(window.__slimvim?.activeUri()?.endsWith('/note-save-as.txt')) &&
        window.__slimvim?.isDirty() === false,
    );
    expect(fs.readFileSync(copyPath, 'utf8')).toBe('saveas-disk-v2\nbeta\n');
    expect(fs.readFileSync(daemon.targetFile, 'utf8')).toBe('disk-v3\nbeta\n');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('WatchEvent auto-reloads clean buffer, flags dirty buffer without overwrite, and flags removal', async ({
  page,
}) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'clean-v1\n' });
  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.isWatching() && s.activeUri()?.startsWith('file://'));
    });

    // Give FSEvents / inotify a brief moment after watch_ack before mutating disk
    await page.waitForTimeout(150);

    // 1. Clean buffer auto-reloads on external modification
    fs.writeFileSync(daemon.targetFile, 'clean-v2-from-disk\n', 'utf8');
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'clean-v2-from-disk\n', {
      timeout: 8000,
    });
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(false);
    await expect(page.locator('#external-banner')).toBeHidden();

    // 2. Dirty buffer preserves local edits and displays external-modification banner
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('Home');
    await page.keyboard.press('i');
    await page.keyboard.type('unsaved-', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.isDirty() === true);

    fs.writeFileSync(daemon.targetFile, 'disk-v3-while-dirty\n', 'utf8');
    await expect(page.locator('#external-banner')).toBeVisible({ timeout: 8000 });
    await expect(page.locator('#external-banner')).toHaveAttribute('data-external-kind', 'modified');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('unsaved-clean-v2-from-disk\n');

    // Clicking Diff opens modal with accurate line diff, then Adopt Remote resolves
    await page.locator('#external-diff-btn').click();
    const modal = page.locator('#conflict-modal');
    await expect(modal).toBeVisible();
    await expect(modal.locator('.conflict-diff-line--remote_only')).toContainText('disk-v3-while-dirty');
    await modal.locator('[data-conflict-action="adopt-remote"]').click();
    await expect(modal).toBeHidden();
    await expect(page.locator('#external-banner')).toBeHidden();
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'disk-v3-while-dirty\n');

    // 3. External deletion preserves in-memory buffer and flags Removed
    fs.unlinkSync(daemon.targetFile);
    await expect(page.locator('#external-banner')).toBeVisible({ timeout: 8000 });
    await expect(page.locator('#external-banner')).toHaveAttribute('data-external-kind', 'removed');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('disk-v3-while-dirty\n');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('opening binary or >16MB file displays dismissible rejection notice without corrupting active buffer', async ({
  page,
}) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'safe buffer content\n' });
  try {
    const binaryFile = path.join(daemon.workdir, 'binary.bin');
    fs.writeFileSync(binaryFile, Buffer.from([0xff, 0xfe, 0x00, 0x80, 0x81]));

    const hugeFile = path.join(daemon.workdir, 'huge.txt');
    const fd = fs.openSync(hugeFile, 'w');
    fs.writeSync(fd, Buffer.alloc(16 * 1024 * 1024 + 1024, 0x61));
    fs.closeSync(fd);

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    const openedBinary = await page.evaluate((p) => window.__slimvim!.openFile(p), binaryFile);
    expect(openedBinary).toBe(false);
    const notice = page.locator('#notice-banner');
    await expect(notice).toBeVisible();
    await expect(notice).toHaveAttribute('data-error-code', 'binary_file');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('safe buffer content\n');

    await page.locator('#notice-dismiss-btn').click();
    await expect(notice).toBeHidden();

    const openedHuge = await page.evaluate((p) => window.__slimvim!.openFile(p), hugeFile);
    expect(openedHuge).toBe(false);
    await expect(notice).toBeVisible();
    await expect(notice).toHaveAttribute('data-error-code', 'file_too_large');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('safe buffer content\n');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('PWA manifest and icons load with HTTP 200, valid slimvim metadata, and #16181d theme color', async ({
  page,
  request,
}) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'pwa check\n' });
  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => Boolean(window.__slimvim?.isReady()));

    const manifestHref = await page.locator('link[rel="manifest"]').getAttribute('href');
    expect(manifestHref).toBe('/manifest.webmanifest');
    const themeMeta = await page.locator('meta[name="theme-color"]').getAttribute('content');
    expect(themeMeta).toBe('#16181d');
    const viewportMeta = await page.locator('meta[name="viewport"]').getAttribute('content');
    expect(viewportMeta).toContain('viewport-fit=cover');

    const manifestResp = await request.get(`${daemon.url}/manifest.webmanifest`);
    expect(manifestResp.status()).toBe(200);
    const manifest = (await manifestResp.json()) as {
      name: string;
      short_name: string;
      display: string;
      start_url: string;
      scope: string;
      background_color: string;
      theme_color: string;
      icons: Array<{ src: string; type: string; sizes: string; purpose?: string }>;
    };
    expect(manifest.name).toBe('slimvim');
    expect(manifest.short_name).toBe('slimvim');
    expect(manifest.display).toBe('standalone');
    expect(manifest.start_url).toBe('/');
    expect(manifest.scope).toBe('/');
    expect(manifest.background_color).toBe('#16181d');
    expect(manifest.theme_color).toBe('#16181d');
    expect(manifest.icons.length).toBeGreaterThanOrEqual(4);

    const htmlIconHrefs = await page.evaluate(() =>
      Array.from(document.querySelectorAll('link[rel="icon"], link[rel="apple-touch-icon"]')).map((el) =>
        el.getAttribute('href'),
      ),
    );
    const iconUrls = new Set<string>([
      ...manifest.icons.map((i) => i.src),
      ...htmlIconHrefs.filter((h): h is string => Boolean(h)),
    ]);

    for (const iconPath of iconUrls) {
      const resp = await request.get(`${daemon.url}${iconPath}`);
      expect(resp.status(), `expected 200 for ${iconPath}`).toBe(200);
      const body = await resp.body();
      expect(body.byteLength, `expected non-zero bytes for ${iconPath}`).toBeGreaterThan(0);
    }

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('direct write_cas PermissionDenied error surfaces dismissible notice and status feedback', async ({
  page,
}) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'locked content\n' });
  const roDir = path.join(daemon.workdir, 'ro-dir');
  const roFile = path.join(roDir, 'locked.txt');
  fs.mkdirSync(roDir, { recursive: true });
  fs.writeFileSync(roFile, 'locked content\n', 'utf8');
  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(roFile)}`);
    await page.waitForFunction((target) => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.endsWith(target));
    }, 'locked.txt');

    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' unsaved', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('locked content unsaved'));

    fs.chmodSync(roDir, 0o555);
    const saved = await page.evaluate(() => window.__slimvim!.save());
    expect(saved).toBe(false);

    const notice = page.locator('#notice-banner');
    await expect(notice).toBeVisible();
    await expect(notice).toHaveAttribute('data-error-code', 'permission_denied');
    await expect(page.locator('#ws-status')).toContainText('save error:');
    await expect(page.locator('#ws-status')).toHaveClass(/is-error/);
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('locked content unsaved\n');

    await page.locator('#notice-dismiss-btn').click();
    await expect(notice).toBeHidden();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    fs.chmodSync(roDir, 0o755);
    await daemon.stop();
  }
});

test('recovery banner clears after :w, Keep Local, and Adopt Remote', async ({ page }) => {
  const { consoleErrors, pageErrors } = attachErrorCollectors(page);
  const daemon = await startDaemon({ initialContent: 'v0\n' });
  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-recovery-clear`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    // 1. Recover WAL edit -> :w clears #recovery-banner
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' via-ex', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'v0 via-ex\n');
    await page.evaluate(() => window.__slimvim!.flushWal());

    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.isConnected() === true);
    await expect(page.locator('#recovery-banner')).toBeVisible();

    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.type(':w\n', { delay: 5 });
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    await expect(page.locator('#recovery-banner')).toBeHidden();
    expect(fs.readFileSync(daemon.targetFile, 'utf8')).toBe('v0 via-ex\n');

    // 2. Recover WAL edit -> conflict -> Keep Local clears #recovery-banner
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' keep', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'v0 via-ex keep\n');
    await page.evaluate(() => window.__slimvim!.flushWal());

    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.isConnected() === true);
    await expect(page.locator('#recovery-banner')).toBeVisible();

    fs.writeFileSync(daemon.targetFile, 'disk-before-keep\n', 'utf8');
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('Control+s');
    const modal = page.locator('#conflict-modal');
    await expect(modal).toBeVisible();
    await modal.locator('[data-conflict-action="keep-local"]').click();
    await expect(modal).toBeHidden();
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    await expect(page.locator('#recovery-banner')).toBeHidden();

    // 3. Recover WAL edit -> conflict -> Adopt Remote clears #recovery-banner
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' adopt', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'v0 via-ex keep adopt\n');
    await page.evaluate(() => window.__slimvim!.flushWal());

    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.isConnected() === true);
    await expect(page.locator('#recovery-banner')).toBeVisible();

    fs.writeFileSync(daemon.targetFile, 'disk-adopted\n', 'utf8');
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('Control+s');
    await expect(modal).toBeVisible();
    await modal.locator('[data-conflict-action="adopt-remote"]').click();
    await expect(modal).toBeHidden();
    await page.waitForFunction(
      () => window.__slimvim?.activeText() === 'disk-adopted\n' && window.__slimvim?.isDirty() === false,
    );
    await expect(page.locator('#recovery-banner')).toBeHidden();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('read-only tab disables mutating conflict modal and external-banner buttons until Take Over', async ({
  context,
}) => {
  const daemon = await startDaemon({ initialContent: 'baseline\n' });
  const tab1 = await context.newPage();
  const tab2 = await context.newPage();
  const err1 = attachErrorCollectors(tab1);
  const err2 = attachErrorCollectors(tab2);

  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-ro-conflict`;
    await tab1.goto(url);
    await tab1.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    // Tab 1 makes an unsaved edit and flushes to WAL
    await tab1.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab1.keyboard.press('A');
    await tab1.keyboard.type(' local', { delay: 5 });
    await tab1.keyboard.press('Escape');
    await tab1.waitForFunction(() => window.__slimvim?.activeText().includes('local'));
    await tab1.evaluate(() => window.__slimvim!.flushWal());

    // Tab 2 opens same session -> starts read-only with dirty WAL buffer
    await tab2.goto(url);
    await tab2.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.isWatching() && s.isDirty());
    });
    expect(await tab2.evaluate(() => window.__slimvim!.isReadOnly())).toBe(true);

    // Give watcher a moment, then mutate disk externally -> external banner opens on Tab 2
    await tab2.waitForTimeout(150);
    fs.writeFileSync(daemon.targetFile, 'disk-changed\n', 'utf8');
    await expect(tab2.locator('#external-banner')).toBeVisible({ timeout: 8000 });

    // Read-only Tab 2 disables mutating external-banner buttons while leaving Diff/Dismiss enabled
    await expect(tab2.locator('#external-adopt-btn')).toBeDisabled();
    await expect(tab2.locator('#external-keep-btn')).toBeDisabled();
    await expect(tab2.locator('#external-diff-btn')).toBeEnabled();
    await expect(tab2.locator('#external-dismiss-btn')).toBeEnabled();

    // Clicking Diff opens modal with mutating actions disabled
    await tab2.locator('#external-diff-btn').click();
    const modal = tab2.locator('#conflict-modal');
    await expect(modal).toBeVisible();
    await expect(modal.locator('[data-conflict-action="keep-local"]')).toBeDisabled();
    await expect(modal.locator('[data-conflict-action="adopt-remote"]')).toBeDisabled();
    await expect(modal.locator('[data-conflict-action="save-as"]')).toBeDisabled();
    await expect(modal.locator('[data-conflict-action="diff"]')).toBeEnabled();
    await expect(modal.locator('[data-conflict-action="dismiss"]')).toBeEnabled();

    // Dismiss modal and take over lock -> mutating buttons become enabled and Adopt Remote works
    await modal.locator('[data-conflict-action="dismiss"]').click();
    await expect(modal).toBeHidden();
    await tab2.locator('#takeover-btn').click();
    await tab2.waitForFunction(() => window.__slimvim?.isReadOnly() === false);

    await expect(tab2.locator('#external-adopt-btn')).toBeEnabled();
    await expect(tab2.locator('#external-keep-btn')).toBeEnabled();

    await tab2.locator('#external-diff-btn').click();
    await expect(modal).toBeVisible();
    await expect(modal.locator('[data-conflict-action="keep-local"]')).toBeEnabled();
    await expect(modal.locator('[data-conflict-action="adopt-remote"]')).toBeEnabled();
    await expect(modal.locator('[data-conflict-action="save-as"]')).toBeEnabled();

    await modal.locator('[data-conflict-action="adopt-remote"]').click();
    await expect(modal).toBeHidden();
    await tab2.waitForFunction(
      () => window.__slimvim?.activeText() === 'disk-changed\n' && window.__slimvim?.isDirty() === false,
    );

    expect(err1.consoleErrors).toEqual([]);
    expect(err1.pageErrors).toEqual([]);
    expect(err2.consoleErrors).toEqual([]);
    expect(err2.pageErrors).toEqual([]);
  } finally {
    await tab2.close();
    await tab1.close();
    await daemon.stop();
  }
});
