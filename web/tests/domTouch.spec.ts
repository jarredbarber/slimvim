import fs from 'node:fs';
import { test, expect, devices } from '@playwright/test';
import { startDaemon } from './helpers';

const MOBILE_CONTEXT = {
  viewport: { width: 390, height: 844 },
  hasTouch: true,
  isMobile: true,
};

test('mobile coarse-pointer activates DomTouchView, toggles with WebGL2View, applies ThemeTokens CSS vars, and resizes on visualViewport', async ({
  browser,
}) => {
  const daemon = await startDaemon({
    initialContent: Array.from({ length: 40 }, (_, i) => `line ${i}`).join('\n'),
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
    // Emulate coarse pointer explicitly in case headless Chromium media feature defaults to fine
    await page.emulateMedia({ reducedMotion: 'no-preference' });
    await page.addInitScript(() => {
      const origMatchMedia = window.matchMedia.bind(window);
      window.matchMedia = (query: string) => {
        if (query === '(pointer: coarse)') {
          return {
            matches: true,
            media: query,
            onchange: null,
            addListener: () => {},
            removeListener: () => {},
            addEventListener: () => {},
            removeEventListener: () => {},
            dispatchEvent: () => false,
          } as MediaQueryList;
        }
        return origMatchMedia(query);
      };
    });

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt'),
      );
    });

    const surface = page.locator('.dom-touch-surface');
    await expect(surface).toBeVisible();
    await expect(page.locator('#editor-canvas')).toBeHidden();
    await expect(page.locator('#files-btn')).toHaveCount(0);
    await expect(page.locator('#settings-btn')).toHaveCount(0);
    await expect(page.locator('#view-toggle-btn')).toHaveCount(0);
    await expect(page.locator('#save-btn')).toHaveCount(0);

    // Verify ThemeTokens CSS variables are applied
    const themeVars = await page.evaluate(() => {
      const root = document.getElementById('dom-touch-root')!;
      const cs = getComputedStyle(root);
      return {
        bg: cs.getPropertyValue('--slimvim-bg').trim(),
        fg: cs.getPropertyValue('--slimvim-fg').trim(),
        cursor: cs.getPropertyValue('--slimvim-cursor').trim(),
        selection: cs.getPropertyValue('--slimvim-selection').trim(),
      };
    });
    expect(themeVars.bg).toBe('#16181d');
    expect(themeVars.fg).toBe('#e4e7ef');
    expect(themeVars.cursor).toBe('#f6c177');
    expect(themeVars.selection).toBe('#2d3b59');

    // Custom ThemeTokens update both WebGL2View and DomTouchView consistently
    await page.evaluate(() => {
      window.__slimvim!.setThemeJson(
        JSON.stringify({
          name: 'custom-light',
          appearance: 'light',
          background: '#fafafa',
          foreground: '#111111',
          selection: '#b4d5fe',
          cursor: '#d9534f',
          gutter_fg: '#777777',
          gutter_bg: '#eeeeee',
          line_highlight: '#f0f0f0',
          status_bg: '#e5e5e5',
          status_fg: '#222222',
          syntax: {},
          diagnostics: {},
        }),
      );
    });
    const updatedBg = await page.evaluate(() =>
      getComputedStyle(document.getElementById('dom-touch-root')!).getPropertyValue('--slimvim-bg').trim(),
    );
    expect(updatedBg).toBe('#fafafa');

    // Simulate soft keyboard opening via visualViewport resize when cursor is on line 30
    await page.evaluate(() => {
      const row30 = document.querySelector('.dom-touch-row[data-line="30"]');
      if (row30 && row30.firstChild) {
        const sel = window.getSelection()!;
        sel.setBaseAndExtent(row30.firstChild, 2, row30.firstChild, 2);
      }
    });
    await page.waitForFunction(() => {
      const snap = window.__slimvim?.domTouchSnapshot();
      return Boolean(snap && snap.selections[0]?.head_line === 30);
    });

    await page.evaluate(() => {
      const vv = window.visualViewport;
      if (vv) {
        Object.defineProperty(vv, 'height', { configurable: true, get: () => 320 });
        vv.dispatchEvent(new Event('resize'));
      }
    });
    await page.waitForFunction(() => {
      const raw = document.documentElement.style.getPropertyValue('--slimvim-visual-viewport-height');
      return raw === '320px';
    });
    const activeRowInView = await page.evaluate(() => {
      const scroller = document.querySelector('.dom-touch-scroller')!;
      const row = document.querySelector('.dom-touch-row[data-line="30"]')!;
      const sRect = scroller.getBoundingClientRect();
      const rRect = row.getBoundingClientRect();
      return rRect.top >= sRect.top - 1 && rRect.bottom <= sRect.bottom + 1;
    });
    expect(activeRowInView).toBe(true);

    // Toggle to WebGL2View via Command Palette (`Control+k` -> `view.toggle_touch`) and back
    await page.keyboard.press('Control+k');
    const paletteInput = page.locator(
      '.touch-overlay-panel[data-overlay-id="command_palette.overlay"] .touch-overlay-input',
    );
    await expect(paletteInput).toBeVisible();
    await paletteInput.fill('Toggle Touch');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov && ov.id === 'command_palette.overlay' && ov.items[0]?.id === 'view.toggle_touch',
      );
    });
    await paletteInput.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.viewKind() === 'webgl2');
    await expect(page.locator('#editor-canvas')).toBeVisible();
    await expect(surface).toBeHidden();

    await page.locator('#editor-canvas').focus();
    await page.keyboard.press('Control+k');
    await page.waitForFunction(
      () => window.__slimvim?.activeOverlay()?.id === 'command_palette.overlay',
    );
    await page.keyboard.type('Toggle Touch');
    await page.waitForFunction(() => {
      const ov = window.__slimvim?.activeOverlay();
      return Boolean(
        ov && ov.id === 'command_palette.overlay' && ov.items[0]?.id === 'view.toggle_touch',
      );
    });
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__slimvim?.viewKind() === 'dom-touch');
    await expect(surface).toBeVisible();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await daemon.stop();
  }
});

test('DomTouchView virtualizes >500 lines and keeps active-selection row pinned across scroll without losing DOM selection', async ({
  browser,
}) => {
  const largeContent = Array.from({ length: 600 }, (_, i) => `row-${i} alpha beta`).join('\n');
  const daemon = await startDaemon({ initialContent: largeContent });
  const context = await browser.newContext(MOBILE_CONTEXT);
  const page = await context.newPage();

  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&view=touch`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt') &&
          s.domTouchSnapshot()?.total_lines === 600,
      );
    });

    const initialMountedCount = await page.locator('.dom-touch-row').count();
    expect(initialMountedCount).toBeGreaterThan(10);
    expect(initialMountedCount).toBeLessThan(80);

    // Place DOM selection on row 2 at UTF-16 offset 6
    await page.evaluate(() => {
      const row2 = document.querySelector('.dom-touch-row[data-line="2"]')!;
      const textNode = row2.firstChild!;
      const sel = window.getSelection()!;
      sel.setBaseAndExtent(textNode, 6, textNode, 6);
    });
    await page.waitForFunction(() => {
      const snap = window.__slimvim?.domTouchSnapshot();
      return Boolean(snap && snap.selections[0]?.head_line === 2 && snap.selections[0]?.head_col_utf16 === 6);
    });

    // Scroll far past row 2 to row 200
    await page.evaluate(() => {
      const scroller = document.querySelector('.dom-touch-scroller')!;
      scroller.scrollTop = 200 * 18;
      scroller.dispatchEvent(new Event('scroll'));
    });

    await page.waitForFunction(() => {
      const snap = window.__slimvim?.domTouchSnapshot();
      return Boolean(
        snap &&
          snap.scroll_line >= 180 &&
          document.querySelector('.dom-touch-row[data-line="2"][data-pinned="true"]') &&
          document.querySelector('.dom-touch-row[data-line="210"]'),
      );
    });

    const postScroll = await page.evaluate(() => {
      const rows = document.querySelectorAll('.dom-touch-row');
      const pinnedRow2 = document.querySelector('.dom-touch-row[data-line="2"]');
      const row10 = document.querySelector('.dom-touch-row[data-line="10"]');
      const sel = window.getSelection()!;
      return {
        mountedCount: rows.length,
        pinnedAttr: pinnedRow2?.getAttribute('data-pinned'),
        row10Present: Boolean(row10),
        selInsideRow2: Boolean(pinnedRow2 && sel.anchorNode && pinnedRow2.contains(sel.anchorNode)),
        anchorOffset: sel.anchorOffset,
        focusOffset: sel.focusOffset,
      };
    });

    expect(postScroll.mountedCount).toBeLessThan(80);
    expect(postScroll.pinnedAttr).toBe('true');
    expect(postScroll.row10Present).toBe(false);
    expect(postScroll.selInsideRow2).toBe(true);
    expect(postScroll.anchorOffset).toBe(6);
    expect(postScroll.focusOffset).toBe(6);
  } finally {
    await context.close();
    await daemon.stop();
  }
});

test('DomTouchView MutationObserver reconciles surrogate pairs, multi-line split/join, IME batching, and beforeinput historyUndo/Redo to daemon', async ({
  browser,
}) => {
  const daemon = await startDaemon({ initialContent: 'hello world\nsecond line' });
  const context = await browser.newContext(MOBILE_CONTEXT);
  const page = await context.newPage();

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  try {
    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&view=touch`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt') &&
          s.activeText() === 'hello world\nsecond line',
      );
    });

    // 1. Direct CharacterData mutation with surrogate-pair emoji
    await page.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'hello 🦀 world';
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 🦀 world\nsecond line');

    // Swap surrogate-pair emoji sharing high surrogate ('😀' -> '😁')
    await page.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'hello 😀 world';
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 😀 world\nsecond line');
    await page.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'hello 😁 world';
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 😁 world\nsecond line');

    // 2. Multi-line split (insert new div sibling) + line join (remove div and merge text)
    await page.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      (row0.firstChild as Text).data = 'hello 😁';
      const splitDiv = document.createElement('div');
      splitDiv.textContent = ' world';
      surface.insertBefore(splitDiv, row1);
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 😁\n world\nsecond line');

    // Join line 1 back into line 0
    await page.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      (row0.firstChild as Text).data = 'hello 😁 world';
      row1.remove();
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 😁 world\nsecond line');

    // 3. IME compositionstart -> intermediate mutations -> compositionend commits ONE UndoStep
    await page.evaluate(() => {
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      const textNode = row1.firstChild!;
      const sel = window.getSelection()!;
      sel.setBaseAndExtent(textNode, 11, textNode, 11);
    });
    await page.waitForFunction(() => {
      const sel = window.__slimvim?.domTouchSnapshot()?.selections[0];
      return Boolean(sel && sel.head_line === 1 && sel.head_col_utf16 === 11);
    });

    const undoNodesBeforeIme = await page.evaluate(() => window.__slimvim!.undoNodeCount());
    await page.evaluate(async () => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      surface.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      (row1.firstChild as Text).data = 'second line n';
      await Promise.resolve();
      (row1.firstChild as Text).data = 'second line ni';
      await Promise.resolve();
      (row1.firstChild as Text).data = 'second line nihao';
    });

    // No intermediate undo nodes recorded during active composition
    expect(await page.evaluate(() => window.__slimvim!.undoNodeCount())).toBe(undoNodesBeforeIme);
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('hello 😁 world\nsecond line');

    await page.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      (row1.firstChild as Text).data = 'second line 你好';
      surface.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '你好' }));
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'hello 😁 world\nsecond line 你好');
    expect(await page.evaluate(() => window.__slimvim!.undoNodeCount())).toBe(undoNodesBeforeIme + 1);
    const postImeSel = await page.evaluate(() => {
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      const sel = window.getSelection()!;
      const snapSel = window.__slimvim?.domTouchSnapshot()?.selections[0];
      return {
        insideRow1: Boolean(sel.anchorNode && row1.contains(sel.anchorNode)),
        anchorOffset: sel.anchorOffset,
        focusOffset: sel.focusOffset,
        headLine: snapSel?.head_line,
        headColUtf16: snapSel?.head_col_utf16,
      };
    });
    expect(postImeSel).toEqual({
      insideRow1: true,
      anchorOffset: 14,
      focusOffset: 14,
      headLine: 1,
      headColUtf16: 14,
    });

    // 4. Cancelable beforeinput historyUndo reverts entire composition and restores DOM selection without adding an edit node
    const undoNodesBeforeHistory = await page.evaluate(() => window.__slimvim!.undoNodeCount());
    const undoResult = await page.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const ev = new InputEvent('beforeinput', {
        inputType: 'historyUndo',
        cancelable: true,
        bubbles: true,
      });
      const dispatchReturn = surface.dispatchEvent(ev);
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      const sel = window.getSelection()!;
      const snapSel = window.__slimvim?.domTouchSnapshot()?.selections[0];
      return {
        defaultPrevented: ev.defaultPrevented,
        dispatchReturn,
        text: window.__slimvim!.activeText(),
        domRow1: row1.textContent,
        undoNodes: window.__slimvim!.undoNodeCount(),
        insideRow1: Boolean(sel.anchorNode && row1.contains(sel.anchorNode)),
        anchorOffset: sel.anchorOffset,
        focusOffset: sel.focusOffset,
        headLine: snapSel?.head_line,
        headColUtf16: snapSel?.head_col_utf16,
      };
    });
    expect(undoResult.defaultPrevented).toBe(true);
    expect(undoResult.dispatchReturn).toBe(false);
    expect(undoResult.text).toBe('hello 😁 world\nsecond line');
    expect(undoResult.domRow1).toBe('second line');
    expect(undoResult.undoNodes).toBe(undoNodesBeforeHistory);
    expect(undoResult.insideRow1).toBe(true);
    expect(undoResult.anchorOffset).toBe(11);
    expect(undoResult.focusOffset).toBe(11);
    expect(undoResult.headLine).toBe(1);
    expect(undoResult.headColUtf16).toBe(11);

    // 5. Cancelable beforeinput historyRedo restores composition and DOM selection without adding an edit node
    const redoResult = await page.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const ev = new InputEvent('beforeinput', {
        inputType: 'historyRedo',
        cancelable: true,
        bubbles: true,
      });
      const dispatchReturn = surface.dispatchEvent(ev);
      const row1 = document.querySelector('.dom-touch-row[data-line="1"]')!;
      const sel = window.getSelection()!;
      const snapSel = window.__slimvim?.domTouchSnapshot()?.selections[0];
      return {
        defaultPrevented: ev.defaultPrevented,
        dispatchReturn,
        text: window.__slimvim!.activeText(),
        domRow1: row1.textContent,
        undoNodes: window.__slimvim!.undoNodeCount(),
        insideRow1: Boolean(sel.anchorNode && row1.contains(sel.anchorNode)),
        anchorOffset: sel.anchorOffset,
        focusOffset: sel.focusOffset,
        headLine: snapSel?.head_line,
        headColUtf16: snapSel?.head_col_utf16,
      };
    });
    expect(redoResult.defaultPrevented).toBe(true);
    expect(redoResult.dispatchReturn).toBe(false);
    expect(redoResult.text).toBe('hello 😁 world\nsecond line 你好');
    expect(redoResult.domRow1).toBe('second line 你好');
    expect(redoResult.undoNodes).toBe(undoNodesBeforeHistory);
    expect(redoResult.insideRow1).toBe(true);
    expect(redoResult.anchorOffset).toBe(14);
    expect(redoResult.focusOffset).toBe(14);
    expect(redoResult.headLine).toBe(1);
    expect(redoResult.headColUtf16).toBe(14);

    // 6. Save via slimvim-daemon and verify UTF-8 persistence on disk
    expect(await page.evaluate(() => window.__slimvim!.save())).toBe(true);
    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('hello 😁 world\nsecond line 你好');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await daemon.stop();
  }
});

test('DomTouchView enforces read-only lock contention across tabs and allows Take Over', async ({
  browser,
}) => {
  const daemon = await startDaemon({ initialContent: 'touch doc' });
  const context = await browser.newContext(MOBILE_CONTEXT);
  const tab1 = await context.newPage();
  const tab2 = await context.newPage();

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  for (const p of [tab1, tab2]) {
    p.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });
    p.on('pageerror', (err) => pageErrors.push(err.message));
  }

  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-touch-lock&view=touch`;
    await tab1.goto(url);
    await tab1.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt'),
      );
    });
    expect(await tab1.evaluate(() => window.__slimvim!.isReadOnly())).toBe(false);

    await tab1.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'touch tab1';
    });
    await tab1.waitForFunction(() => window.__slimvim?.activeText() === 'touch tab1');
    await tab1.evaluate(() => window.__slimvim!.flushWal());

    // Open Tab 2 to the same session -> read-only DomTouchView with Take Over banner
    await tab2.goto(url);
    await tab2.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt'),
      );
    });
    expect(await tab2.evaluate(() => window.__slimvim!.isReadOnly())).toBe(true);
    expect(await tab2.evaluate(() => window.__slimvim!.domTouchSnapshot()?.read_only)).toBe(true);
    await expect(tab2.locator('#readonly-banner')).toBeVisible();
    await expect(tab2.locator('#takeover-btn')).toBeVisible();
    expect(await tab2.evaluate(() => window.__slimvim!.activeText())).toBe('touch tab1');

    // Selection navigation still works on read-only Tab 2
    await tab2.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      const sel = window.getSelection()!;
      sel.setBaseAndExtent(row0.firstChild!, 5, row0.firstChild!, 5);
    });
    await tab2.waitForFunction(() => window.__slimvim?.domTouchSnapshot()?.selections[0]?.head_col_utf16 === 5);

    // Cancelable beforeinput insertText and historyUndo are blocked on read-only Tab 2
    const blockedInput = await tab2.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface')!;
      const ev = new InputEvent('beforeinput', {
        inputType: 'insertText',
        data: 'X',
        cancelable: true,
        bubbles: true,
      });
      const dispatchReturn = surface.dispatchEvent(ev);
      const undoEv = new InputEvent('beforeinput', {
        inputType: 'historyUndo',
        cancelable: true,
        bubbles: true,
      });
      surface.dispatchEvent(undoEv);
      return {
        defaultPrevented: ev.defaultPrevented,
        dispatchReturn,
        text: window.__slimvim!.activeText(),
      };
    });
    expect(blockedInput.defaultPrevented).toBe(true);
    expect(blockedInput.dispatchReturn).toBe(false);
    expect(blockedInput.text).toBe('touch tab1');

    // Direct DOM mutation on read-only Tab 2 is rejected and reverted in DOM
    await tab2.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'BLOCKED';
    });
    await expect
      .poll(() => tab2.locator('.dom-touch-row[data-line="0"]').textContent(), { timeout: 5000 })
      .toBe('touch tab1');
    expect(await tab2.evaluate(() => window.__slimvim!.activeText())).toBe('touch tab1');

    // Take Over on Tab 2 -> Tab 2 becomes editable, Tab 1 demotes to read-only
    await tab2.locator('#takeover-btn').click();
    await tab2.waitForFunction(() => window.__slimvim?.isReadOnly() === false);
    await tab1.waitForFunction(() => window.__slimvim?.isReadOnly() === true);
    await expect(tab2.locator('#readonly-banner')).toBeHidden();
    await expect(tab1.locator('#readonly-banner')).toBeVisible();

    // Demoted Tab 1 rejects DOM edits and reverts DOM
    await tab1.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'DEMOTED';
    });
    await expect
      .poll(() => tab1.locator('.dom-touch-row[data-line="0"]').textContent(), { timeout: 5000 })
      .toBe('touch tab1');
    expect(await tab1.evaluate(() => window.__slimvim!.activeText())).toBe('touch tab1');

    // Tab 2 edits in DomTouchView and saves to daemon
    await tab2.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'touch tab1 + tab2';
    });
    await tab2.waitForFunction(() => window.__slimvim?.activeText() === 'touch tab1 + tab2');
    expect(await tab2.evaluate(() => window.__slimvim!.save())).toBe(true);
    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('touch tab1 + tab2');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await daemon.stop();
  }
});

test('DomTouchView restores focus when conflict modal closes, syncs overlays, and applies dynamic Config theme', async ({
  browser,
}) => {
  const daemon = await startDaemon({ initialContent: 'touch modal base\n' });
  const context = await browser.newContext(MOBILE_CONTEXT);
  const page = await context.newPage();

  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  try {
    // Capture WebSocket instance so test can simulate an unsolicited dynamic Config push
    await page.addInitScript(() => {
      const OrigWs = window.WebSocket;
      (window as unknown as { __slimvimSockets?: WebSocket[] }).__slimvimSockets = [];
      window.WebSocket = class extends OrigWs {
        constructor(url: string | URL, protocols?: string | string[]) {
          super(url, protocols);
          (window as unknown as { __slimvimSockets: WebSocket[] }).__slimvimSockets.push(this);
        }
      } as typeof WebSocket;
    });

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&view=touch`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(
        s &&
          s.isReady() &&
          s.isConnected() &&
          s.viewKind() === 'dom-touch' &&
          s.activeUri()?.endsWith('note.txt'),
      );
    });

    // 1. Dynamic SystemResponse::Config applies DomTouchView CSS theme variables
    await page.evaluate(() => {
      const sockets = (window as unknown as { __slimvimSockets?: WebSocket[] }).__slimvimSockets ?? [];
      const ws = sockets.at(-1);
      if (!ws) throw new Error('missing WebSocket');
      const payload = {
        jsonrpc: '2.0',
        id: null,
        kind: 'config',
        result: {
          version: 1,
          enabled_plugins: [],
          disabled_plugins: [],
          plugin_settings: {},
          keymaps: [],
          theme: {
            name: 'dynamic-push',
            appearance: 'light',
            background: '#f5f2eb',
            foreground: '#1e1e2e',
            selection: '#d2e3fc',
            cursor: '#e06c75',
            gutter_fg: '#6c7086',
            gutter_bg: '#e6e2d8',
            line_highlight: '#ebe7de',
            status_bg: '#dcd7cc',
            status_fg: '#1e1e2e',
            syntax: {},
            diagnostics: {},
          },
          max_file_bytes: 16777216,
          max_syntax_bytes: 4194304,
        },
      };
      ws.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(payload) }));
    });
    await expect
      .poll(() =>
        page.evaluate(() =>
          getComputedStyle(document.getElementById('dom-touch-root')!)
            .getPropertyValue('--slimvim-bg')
            .trim(),
        ),
      )
      .toBe('#f5f2eb');

    // 2. Overlay syncs in dom-touch mode (including during syncLayout on resize)
    await page.evaluate(() => window.__slimvim!.dispatchCommand('picker.files'));
    await expect(page.locator('#lsp-overlay')).toBeVisible();
    await expect(page.locator('#lsp-overlay')).toContainText('note.txt');
    await page.evaluate(() => window.dispatchEvent(new Event('resize')));
    await expect(page.locator('#lsp-overlay')).toBeVisible();
    await page.evaluate(() => window.__slimvim!.dispatchCommand('picker.close'));
    await expect(page.locator('#lsp-overlay')).toBeHidden();

    // 3. Closing conflict modal in dom-touch mode restores focus to .dom-touch-surface
    await page.evaluate(() => {
      const row0 = document.querySelector('.dom-touch-row[data-line="0"]')!;
      (row0.firstChild as Text).data = 'touch local edit';
    });
    await page.waitForFunction(() => window.__slimvim?.activeText() === 'touch local edit\n');
    fs.writeFileSync(daemon.targetFile, 'touch remote edit\n', 'utf8');

    expect(await page.evaluate(() => window.__slimvim!.save())).toBe(false);
    const modal = page.locator('#conflict-modal');
    await expect(modal).toBeVisible();

    await modal.locator('[data-conflict-action="dismiss"]').click();
    await expect(modal).toBeHidden();

    const focusedSurface = await page.evaluate(() => {
      const surface = document.querySelector('.dom-touch-surface');
      return Boolean(surface && document.activeElement === surface);
    });
    expect(focusedSurface).toBe(true);

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await context.close();
    await daemon.stop();
  }
});
