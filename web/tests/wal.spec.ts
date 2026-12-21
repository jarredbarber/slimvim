import fs from 'node:fs';
import { test, expect } from '@playwright/test';
import { crc32Ieee, createWalBackend, OpfsSyncWalBackend } from '../src/wal/storageBackend';
import { SessionLockManager } from '../src/wal/sessionLock';
import { inferLanguageId } from '../src/main';
import { startDaemon } from './helpers';

function makeTestFrame(record: unknown): Uint8Array {
  const payload = new TextEncoder().encode(JSON.stringify(record));
  const out = new Uint8Array(14 + payload.length);
  out[0] = 0x53; // 'S'
  out[1] = 0x56; // 'V'
  out[2] = 0x57; // 'W'
  out[3] = 0x4c; // 'L'
  out[4] = 1; // version
  out[5] = 0; // flags
  const view = new DataView(out.buffer);
  view.setUint32(6, payload.length, true);
  view.setUint32(10, crc32Ieee(payload), true);
  out.set(payload, 14);
  return out;
}

test('inferLanguageId aligns with Rust extension table and only inspects final path segment', () => {
  expect(inferLanguageId('file:///app/Component.tsx')).toBe('tsx');
  expect(inferLanguageId('file:///app/Component.jsx')).toBe('javascript');
  expect(inferLanguageId('file:///app/index.js')).toBe('javascript');
  expect(inferLanguageId('file:///app/mod.mjs')).toBe('javascript');
  expect(inferLanguageId('file:///app/mod.cjs')).toBe('javascript');
  expect(inferLanguageId('file:///app/README.markdown')).toBe('markdown');
  expect(inferLanguageId('file:///app/README.md')).toBe('markdown');
  expect(inferLanguageId('rs')).toBeNull();
  expect(inferLanguageId('/dir.rs/Makefile')).toBeNull();
  expect(inferLanguageId('file:///dir.rs/Makefile')).toBeNull();
  expect(inferLanguageId('mem://scratch')).toBeNull();
});

test('OpfsSyncWalBackend appends, compacts on clearBuffer, and releases/reacquires SyncAccessHandle', async () => {
  let backingBytes = new Uint8Array(0);
  let handleOpen = false;
  let flushCount = 0;

  const mockSyncHandle = {
    getSize: () => backingBytes.byteLength,
    read: (target: ArrayBufferView, opts?: { at?: number }) => {
      const at = opts?.at ?? 0;
      const dst = new Uint8Array(target.buffer, target.byteOffset, target.byteLength);
      const slice = backingBytes.subarray(at, at + dst.byteLength);
      dst.set(slice);
      return slice.byteLength;
    },
    write: (src: ArrayBufferView, opts?: { at?: number }) => {
      const at = opts?.at ?? 0;
      const srcBytes = new Uint8Array(src.buffer, src.byteOffset, src.byteLength);
      const needed = Math.max(backingBytes.byteLength, at + srcBytes.byteLength);
      if (needed > backingBytes.byteLength) {
        const grown = new Uint8Array(needed);
        grown.set(backingBytes);
        backingBytes = grown;
      }
      backingBytes.set(srcBytes, at);
      return srcBytes.byteLength;
    },
    truncate: (newSize: number) => {
      backingBytes = backingBytes.slice(0, newSize);
    },
    flush: () => {
      flushCount += 1;
    },
    close: () => {
      handleOpen = false;
    },
  };

  const prevNavigator = globalThis.navigator;
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      storage: {
        getDirectory: async () => ({
          getDirectoryHandle: async () => ({
            getFileHandle: async () => ({
              getFile: async () => new File([backingBytes], 'test.wal'),
              createSyncAccessHandle: async () => {
                if (handleOpen) throw new Error('NoModificationAllowedError');
                handleOpen = true;
                return mockSyncHandle;
              },
            }),
          }),
        }),
      },
    },
  });

  try {
    const backend = await OpfsSyncWalBackend.open('unit-opfs', false);
    expect(backend.kind).toBe('opfs');
    expect(handleOpen).toBe(true);

    const f1 = makeTestFrame({ Snapshot: { uri: 'file:///a.txt' } });
    const f2 = makeTestFrame({ Tx: { uri: 'file:///a.txt', seq: 1 } });
    const f3 = makeTestFrame({ Snapshot: { uri: 'file:///b.txt' } });

    await backend.writeSnapshot('file:///a.txt', f1);
    await backend.appendTx('file:///a.txt', f2);
    await backend.writeSnapshot('file:///b.txt', f3);
    await backend.flush();
    expect(flushCount).toBeGreaterThanOrEqual(1);

    const loadedAll = await backend.loadSessionBytes();
    expect(loadedAll.byteLength).toBe(f1.byteLength + f2.byteLength + f3.byteLength);

    // Clear buffer a.txt -> compacts down to only b.txt
    await backend.clearBuffer('file:///a.txt');
    const afterClearA = await backend.loadSessionBytes();
    expect(Array.from(afterClearA)).toEqual(Array.from(f3));

    // Demote to read-only closes SyncAccessHandle; promoting re-opens it
    await backend.setReadOnly(true);
    expect(handleOpen).toBe(false);
    await backend.setReadOnly(false);
    expect(handleOpen).toBe(true);

    // Clear buffer not in activeBuffers while other buffers are dirty -> must NOT rewrite/flush
    const flushesBeforeUnknownClear = flushCount;
    await backend.clearBuffer('file:///unknown.txt');
    expect(flushCount).toBe(flushesBeforeUnknownClear);
    expect((await backend.loadSessionBytes()).byteLength).toBe(f3.byteLength);

    await backend.clearBuffer('file:///b.txt');
    expect((await backend.loadSessionBytes()).byteLength).toBe(0);
    await backend.close();
    expect(handleOpen).toBe(false);
  } finally {
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: prevNavigator,
    });
  }
});

test('createWalBackend falls back transparently to IndexedDB when OPFS is unavailable', async () => {
  const prevNavigator = globalThis.navigator;
  const prevIndexedDb = globalThis.indexedDB;

  const idbRows: Array<{ id: number; sessionId: string; uri: string; kind: string; frame: Uint8Array }> = [];
  let nextRowId = 1;

  const makeRequest = <T>(run: () => T): IDBRequest<T> => {
    const req = {
      result: undefined as unknown as T,
      error: null,
      onsuccess: null as null | (() => void),
      onerror: null as null | (() => void),
    };
    queueMicrotask(() => {
      req.result = run();
      req.onsuccess?.();
    });
    return req as unknown as IDBRequest<T>;
  };

  const mockIdb = {
    open: () => {
      const req = {
        result: null as unknown as IDBDatabase,
        error: null,
        onupgradeneeded: null as null | (() => void),
        onsuccess: null as null | (() => void),
        onerror: null as null | (() => void),
      };
      const db = {
        objectStoreNames: { contains: () => true },
        transaction: (_storeName: string, _mode: IDBTransactionMode) => {
          const tx = {
            error: null,
            oncomplete: null as null | (() => void),
            onerror: null as null | (() => void),
            onabort: null as null | (() => void),
            objectStore: () => ({
              add: (row: { sessionId: string; uri: string; kind: string; frame: Uint8Array }) => {
                idbRows.push({ id: nextRowId++, ...row });
              },
              index: (indexName: string) => ({
                openCursor: (range: { value: [string, string] }) => {
                  const [sid, uri] = range.value;
                  const matches = idbRows.filter((r) => r.sessionId === sid && r.uri === uri);
                  let idx = 0;
                  const cursorReq = {
                    result: null as unknown as IDBCursorWithValue | null,
                    onsuccess: null as null | (() => void),
                  };
                  const advance = () => {
                    queueMicrotask(() => {
                      if (idx < matches.length) {
                        const row = matches[idx++];
                        cursorReq.result = {
                          delete: () => {
                            const pos = idbRows.findIndex((r) => r.id === row.id);
                            if (pos >= 0) idbRows.splice(pos, 1);
                          },
                          continue: advance,
                        } as unknown as IDBCursorWithValue;
                      } else {
                        cursorReq.result = null;
                      }
                      cursorReq.onsuccess?.();
                    });
                  };
                  advance();
                  return cursorReq;
                },
                getAll: (range: { value: string }) => {
                  const sid = indexName === 'by_session' ? range.value : '';
                  return makeRequest(() => idbRows.filter((r) => r.sessionId === sid));
                },
              }),
            }),
          };
          setTimeout(() => tx.oncomplete?.(), 5);
          return tx;
        },
        close: () => {},
      } as unknown as IDBDatabase;
      req.result = db;
      queueMicrotask(() => req.onsuccess?.());
      return req;
    },
  } as unknown as IDBFactory;

  const prevKeyRange = globalThis.IDBKeyRange;
  Object.defineProperty(globalThis, 'IDBKeyRange', {
    configurable: true,
    value: { only: (value: unknown) => ({ value }) },
  });
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: { storage: {} },
  });
  Object.defineProperty(globalThis, 'indexedDB', {
    configurable: true,
    value: mockIdb,
  });

  try {
    const backend = await createWalBackend({
      sessionId: 'fallback-test',
      readOnly: false,
      preferredBackend: 'auto',
    });
    expect(backend.kind).toBe('indexeddb');

    const snap = makeTestFrame({ Snapshot: { uri: 'file:///idb.txt' } });
    const tx = makeTestFrame({ Tx: { uri: 'file:///idb.txt', seq: 1 } });
    await backend.writeSnapshot('file:///idb.txt', snap);
    await backend.appendTx('file:///idb.txt', tx);

    const bytes = await backend.loadSessionBytes();
    expect(bytes.byteLength).toBe(snap.byteLength + tx.byteLength);

    await backend.clearBuffer('file:///idb.txt');
    expect((await backend.loadSessionBytes()).byteLength).toBe(0);
    await backend.close();
  } finally {
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: prevNavigator });
    Object.defineProperty(globalThis, 'indexedDB', { configurable: true, value: prevIndexedDb });
    Object.defineProperty(globalThis, 'IDBKeyRange', { configurable: true, value: prevKeyRange });
  }
});

test('OPFS WAL persists unsaved edits across reload and clears on write_cas save', async ({ page }) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({ initialContent: 'hello world\n' });
  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-opfs`;
    await page.goto(url);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    expect(await page.evaluate(() => window.__slimvim!.walBackend())).toBe('opfs');
    const initialBaseRev = await page.evaluate(() => window.__slimvim!.baseRevisionJson());
    expect(initialBaseRev).toBeTruthy();

    // Make unsaved edits without saving, then undo/redo and verify pagehide + reload recovery without manual flushWal()
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.keyboard.press('End');
    await page.keyboard.type(' unsaved_opfs', { delay: 5 });
    await page.keyboard.press('!');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('unsaved_opfs!'));

    // Undo "!" (Ctrl+Z) -> should restore " unsaved_opfs" AND keep "!" redoable across reload
    await page.keyboard.press('Control+z');
    await page.waitForFunction(
      () => window.__slimvim?.activeText() === 'hello world unsaved_opfs\n',
    );
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);

    // Wait briefly for worker message roundtrip, then reload (fires pagehide best-effort flush)
    await page.waitForTimeout(100);
    await page.reload();

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeText().includes('unsaved_opfs'));
    });

    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe(
      'hello world unsaved_opfs\n',
    );
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    expect(await page.evaluate(() => window.__slimvim!.baseRevisionJson())).toBe(initialBaseRev);
    await expect(page.locator('#recovery-banner')).toBeVisible();
    // Disk still has original clean contents until user saves
    expect(fs.readFileSync(daemon.targetFile, 'utf8')).toBe('hello world\n');

    // Redo after reload proves UndoTree survived WAL replay
    await page.locator('#editor-canvas').click();
    await page.keyboard.press('Control+y');
    await page.waitForFunction(
      () => window.__slimvim?.activeText() === 'hello world unsaved_opfs!\n',
    );
    // Undo back to "hello world unsaved_opfs\n" before saving
    await page.keyboard.press('Control+z');
    await page.waitForFunction(
      () => window.__slimvim?.activeText() === 'hello world unsaved_opfs\n',
    );

    // Save via Ctrl+S (write_cas) and verify WAL clears
    await page.locator('#editor-canvas').click();
    await page.keyboard.press('Control+s');
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    await expect(page.locator('#recovery-banner')).toBeHidden();

    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('hello world unsaved_opfs\n');

    // Reload after clean save -> loads clean file without replaying stale edits
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('hello world unsaved_opfs\n');
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(false);
    await expect(page.locator('#recovery-banner')).toBeHidden();

    // Verify Discard recovery clears WAL and restores disk contents
    await page.locator('#editor-canvas').click();
    await page.keyboard.press('i');
    await page.keyboard.type('discard_me', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('discard_me'));
    await page.evaluate(() => window.__slimvim!.flushWal());
    await page.reload();
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('discard_me'));
    await expect(page.locator('#recovery-banner')).toBeVisible();
    await page.locator('#discard-wal-btn').click();
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe(
      'hello world unsaved_opfs\n',
    );
    await expect(page.locator('#recovery-banner')).toBeHidden();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('IndexedDB WAL fallback persists edits across reload and clears on write_cas save', async ({ page }) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({ initialContent: 'idb baseline\n' });
  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-idb&walBackend=indexeddb`;
    await page.goto(url);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    expect(await page.evaluate(() => window.__slimvim!.walBackend())).toBe('indexeddb');
    const initialBaseRev = await page.evaluate(() => window.__slimvim!.baseRevisionJson());

    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.keyboard.press('End');
    await page.keyboard.type(' + idb_edit', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('idb_edit'));
    await page.evaluate(() => window.__slimvim!.flushWal());

    // Reload and verify recovery from IndexedDB
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeText().includes('idb_edit'));
    });

    expect(await page.evaluate(() => window.__slimvim!.walBackend())).toBe('indexeddb');
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    expect(await page.evaluate(() => window.__slimvim!.baseRevisionJson())).toBe(initialBaseRev);

    // Save and confirm WAL is cleared on subsequent reload
    await page.locator('#editor-canvas').click();
    await page.keyboard.press('Control+s');
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);

    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('idb baseline + idb_edit\n');

    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(false);
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('idb baseline + idb_edit\n');

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('two-tab navigator.locks opens Tab 2 read-only and Take Over transfers lock and demotes Tab 1', async ({
  context,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const unhandledRejections: string[] = [];

  const attachListeners = (p: import('@playwright/test').Page) => {
    p.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });
    p.on('pageerror', (err) => pageErrors.push(err.message));
  };

  const daemon = await startDaemon({ initialContent: 'shared doc\n' });
  const tab1 = await context.newPage();
  const tab2 = await context.newPage();
  for (const p of [tab1, tab2]) {
    await p.addInitScript(() => {
      window.addEventListener('unhandledrejection', (ev) => {
        const list = ((window as unknown as { __unhandledRejections?: string[] }).__unhandledRejections ??=
          []);
        list.push(ev.reason instanceof Error ? ev.reason.message : String(ev.reason));
      });
    });
  }
  attachListeners(tab1);
  attachListeners(tab2);

  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-lock`;
    await tab1.goto(url);
    await tab1.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });
    expect(await tab1.evaluate(() => window.__slimvim!.isReadOnly())).toBe(false);

    // Tab 1 makes an unsaved edit
    await tab1.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab1.keyboard.press('i');
    await tab1.keyboard.press('End');
    await tab1.keyboard.type(' tab1', { delay: 5 });
    await tab1.keyboard.press('Escape');
    await tab1.waitForFunction(() => window.__slimvim?.activeText().includes('tab1'));
    await tab1.evaluate(() => window.__slimvim!.flushWal());

    // Open Tab 2 to the same session -> must start read-only with Take Over banner
    await tab2.goto(url);
    await tab2.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    expect(await tab2.evaluate(() => window.__slimvim!.isReadOnly())).toBe(true);
    await expect(tab2.locator('#readonly-banner')).toBeVisible();
    await expect(tab2.locator('#takeover-btn')).toBeVisible();
    expect(await tab2.evaluate(() => window.__slimvim!.activeText())).toContain('tab1');

    // Cursor navigation on dirty read-only Tab 2 must succeed without WAL errors or unhandled rejections
    await tab2.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab2.keyboard.press('Home');
    await tab2.waitForFunction(() => window.__slimvim?.cursorCol() !== null);
    const colAtHome = await tab2.evaluate(() => window.__slimvim!.cursorCol()!);
    await tab2.keyboard.press('ArrowRight');
    await tab2.waitForFunction((c) => window.__slimvim?.cursorCol() === c + 1, colAtHome);
    await tab2.keyboard.press('End');
    await tab2.waitForFunction((c) => (window.__slimvim?.cursorCol() ?? 0) > c + 1, colAtHome);

    // Edits in read-only Tab 2 must be rejected
    await tab2.keyboard.type('BLOCKED', { delay: 5 });
    expect(await tab2.evaluate(() => window.__slimvim!.activeText())).not.toContain('BLOCKED');

    // Click Take Over on Tab 2 -> Tab 2 becomes editable owner, Tab 1 demotes to read-only
    await tab2.locator('#takeover-btn').click();
    await tab2.waitForFunction(() => window.__slimvim?.isReadOnly() === false);
    await tab1.waitForFunction(() => window.__slimvim?.isReadOnly() === true);

    await expect(tab2.locator('#readonly-banner')).toBeHidden();
    await expect(tab1.locator('#readonly-banner')).toBeVisible();

    // Cursor navigation + edit attempt in demoted dirty Tab 1 must emit zero WAL errors
    await tab1.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab1.keyboard.press('End');
    const tab1ColBefore = await tab1.evaluate(() => window.__slimvim!.cursorCol()!);
    await tab1.keyboard.press('Home');
    await tab1.waitForFunction((c) => (window.__slimvim?.cursorCol() ?? c) < c, tab1ColBefore);
    await tab1.keyboard.type('DEMOTED', { delay: 5 });
    expect(await tab1.evaluate(() => window.__slimvim!.activeText())).not.toContain('DEMOTED');

    // Tab 2 now owns WAL and can edit and save
    expect(await tab2.evaluate(() => window.__slimvim!.activeText())).toContain('tab1');
    expect(await tab2.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    await tab2.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab2.keyboard.press('i');
    await tab2.keyboard.press('End');
    await tab2.keyboard.type(' + tab2', { delay: 5 });
    await tab2.keyboard.press('Escape');
    await tab2.waitForFunction(() => window.__slimvim?.activeText().includes('tab1 + tab2'));

    // Reverse Take Over: Tab 1 reclaims ownership and sees Tab 2's latest WAL edits, then saves
    await tab1.locator('#takeover-btn').click();
    await tab1.waitForFunction(() => window.__slimvim?.isReadOnly() === false);
    await tab2.waitForFunction(() => window.__slimvim?.isReadOnly() === true);
    await expect(tab1.locator('#readonly-banner')).toBeHidden();
    await expect(tab2.locator('#readonly-banner')).toBeVisible();
    expect(await tab1.evaluate(() => window.__slimvim!.activeText())).toBe(
      'shared doc tab1 + tab2\n',
    );
    expect(await tab1.evaluate(() => window.__slimvim!.isDirty())).toBe(true);

    await tab1.locator('#editor-canvas').click();
    await tab1.keyboard.press('Control+s');
    await tab1.waitForFunction(() => window.__slimvim?.isDirty() === false);

    await expect
      .poll(() => fs.readFileSync(daemon.targetFile, 'utf8'), { timeout: 5000 })
      .toBe('shared doc tab1 + tab2\n');

    for (const p of [tab1, tab2]) {
      const reasons = await p.evaluate(
        () => (window as unknown as { __unhandledRejections?: string[] }).__unhandledRejections ?? [],
      );
      unhandledRejections.push(...reasons);
    }

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(unhandledRejections).toEqual([]);
  } finally {
    await tab2.close();
    await tab1.close();
    await daemon.stop();
  }
});

test('SessionLockManager concurrent takeOver() resolves without deadlock and times out cleanly if owner hangs', async () => {
  const prevNavigator = globalThis.navigator;
  const heldLocks = new Set<string>();
  const waitersByName = new Map<string, Array<() => void>>();

  const releaseLockName = (name: string): void => {
    heldLocks.delete(name);
    const next = waitersByName.get(name)?.shift();
    next?.();
  };

  const mockLocks = {
    request: async (
      name: string,
      optionsOrCb: LockOptions | ((lock: Lock | null) => Promise<unknown>),
      maybeCb?: (lock: Lock | null) => Promise<unknown>,
    ) => {
      const options = typeof optionsOrCb === 'function' ? {} : optionsOrCb;
      const cb = typeof optionsOrCb === 'function' ? optionsOrCb : maybeCb!;

      if (options.ifAvailable) {
        if (heldLocks.has(name)) {
          return cb(null);
        }
        heldLocks.add(name);
        try {
          return await cb({ name, mode: 'exclusive' } as Lock);
        } finally {
          releaseLockName(name);
        }
      }

      while (heldLocks.has(name)) {
        await new Promise<void>((resolve) => {
          const queue = waitersByName.get(name) ?? [];
          queue.push(resolve);
          waitersByName.set(name, queue);
        });
      }
      heldLocks.add(name);
      try {
        return await cb({ name, mode: 'exclusive' } as Lock);
      } finally {
        releaseLockName(name);
      }
    },
  };

  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: { locks: mockLocks },
  });

  const sessionId = `unit-lock-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  const owner = new SessionLockManager(sessionId, { onOwnershipChange: () => {} });
  const contenderA = new SessionLockManager(sessionId, { onOwnershipChange: () => {} });
  const contenderB = new SessionLockManager(sessionId, { onOwnershipChange: () => {} });

  try {
    expect(await owner.acquireInitial()).toBe(true);
    expect(await contenderA.acquireInitial()).toBe(false);
    expect(await contenderB.acquireInitial()).toBe(false);

    const results = await Promise.race([
      Promise.all([contenderA.takeOver(), contenderB.takeOver()]),
      new Promise<'timeout'>((resolve) => setTimeout(() => resolve('timeout'), 1500)),
    ]);

    expect(results).not.toBe('timeout');
    const managers = [owner, contenderA, contenderB];
    const owners = managers.filter((m) => m.isOwner());
    expect(owners).toHaveLength(1);
    expect(owner.isOwner()).toBe(false);

    // Timeout cleanly when an owner does not release within timeoutMs
    let unreleasable = true;
    const hungLockSession = `unit-hung-${Date.now()}`;
    const hungWaiter = new SessionLockManager(hungLockSession, { onOwnershipChange: () => {} });
    await mockLocks.request(
      `slimvim:wal-session:${hungLockSession}`,
      { ifAvailable: true },
      async () => {
        const timedOut = await hungWaiter.takeOver({ timeoutMs: 60, retryIntervalMs: 10 });
        expect(timedOut).toBe(false);
        expect(hungWaiter.isOwner()).toBe(false);
        unreleasable = false;
      },
    );
    expect(unreleasable).toBe(false);
    await hungWaiter.dispose();

    // dispose() on current owner invokes onOwnershipChange(false)
    let ownerNotified = false;
    const disposeSession = `unit-dispose-${Date.now()}`;
    const disposableOwner = new SessionLockManager(disposeSession, {
      onOwnershipChange: (isOwner) => {
        if (!isOwner) ownerNotified = true;
      },
    });
    expect(await disposableOwner.acquireInitial()).toBe(true);
    await disposableOwner.dispose();
    expect(disposableOwner.isOwner()).toBe(false);
    expect(ownerNotified).toBe(true);
  } finally {
    await owner.dispose();
    await contenderA.dispose();
    await contenderB.dispose();
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: prevNavigator,
    });
  }
});

test('startup WAL recovery preserves focus on non-default buffer (mem://scratch) on daemon connect', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({ initialContent: 'workspace default\n' });
  try {
    // First visit offline so user edits mem://scratch and flushes to WAL
    await page.goto(`${daemon.url}/?offline=1&session=e2e-scratch-recover`);
    await page.waitForFunction(() => Boolean(window.__slimvim?.isReady()));
    expect(await page.evaluate(() => window.__slimvim!.activeUri())).toBe('mem://scratch');

    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.keyboard.type('unsaved scratch note', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('unsaved scratch note'));
    await page.evaluate(() => window.__slimvim!.flushWal());

    // Reload online without ?file=... -> daemon connects and resolves default target (note.txt)
    await page.goto(`${daemon.url}/?session=e2e-scratch-recover`);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected());
    });
    // Give any async post-connect open_document a moment if buggy
    await page.waitForTimeout(150);

    expect(await page.evaluate(() => window.__slimvim!.activeUri())).toBe('mem://scratch');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('unsaved scratch note');
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(true);
    await expect(page.locator('#recovery-banner')).toBeVisible();
    await expect(page.locator('#recovery-banner-text')).toContainText('mem://scratch');

    // Discarding recovery clears mem://scratch rather than clobbering/clearing note.txt
    await page.locator('#discard-wal-btn').click();
    await page.waitForFunction(() => window.__slimvim?.isDirty() === false);
    expect(await page.evaluate(() => window.__slimvim!.activeUri())).toBe('mem://scratch');
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('');
    await expect(page.locator('#recovery-banner')).toBeHidden();

    // Reloading after discard opens default workspace file cleanly with no recovery banner
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });
    expect(await page.evaluate(() => window.__slimvim!.activeText())).toBe('workspace default\n');
    expect(await page.evaluate(() => window.__slimvim!.isDirty())).toBe(false);
    await expect(page.locator('#recovery-banner')).toBeHidden();

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('beforeunload / persisted pagehide keep editor writable and WAL consistent; non-persisted pagehide demotes consistently', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({ initialContent: 'bfcache baseline\n' });
  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-pagehide`;
    await page.goto(url);
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    // Simulate canceled navigation (beforeunload) and bfcache enter (pagehide persisted=true)
    await page.evaluate(() => {
      window.dispatchEvent(new Event('beforeunload', { cancelable: true }));
      window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }));
    });
    await page.waitForTimeout(50);

    expect(await page.evaluate(() => window.__slimvim!.isReadOnly())).toBe(false);
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('A');
    await page.keyboard.type(' + persisted_ok', { delay: 5 });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().includes('persisted_ok'));
    // Must flush to WAL without "WAL writer is read-only" error
    await page.evaluate(() => window.__slimvim!.flushWal());
    await expect(page.locator('#ws-status')).toHaveText('connected');

    // Reloading proves persisted_ok actually reached WAL, and non-persisted pagehide demotes cleanly
    await page.reload();
    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeText().includes('persisted_ok'));
    });

    // Simulate non-persisted pagehide -> must keep editor.isReadOnly() consistent with WAL disposal
    await page.evaluate(() => {
      window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: false }));
    });
    await page.waitForFunction(() => window.__slimvim?.isReadOnly() === true);

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});

test('concurrent takeOver() across two read-only tabs resolves cleanly without deadlock', async ({
  context,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const unhandledRejections: string[] = [];

  const daemon = await startDaemon({ initialContent: 'contend doc\n' });
  const tab1 = await context.newPage();
  const tab2 = await context.newPage();
  const tab3 = await context.newPage();
  for (const p of [tab1, tab2, tab3]) {
    p.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrors.push(msg.text());
    });
    p.on('pageerror', (err) => pageErrors.push(err.message));
    await p.addInitScript(() => {
      window.addEventListener('unhandledrejection', (ev) => {
        const list = ((window as unknown as { __unhandledRejections?: string[] }).__unhandledRejections ??=
          []);
        list.push(ev.reason instanceof Error ? ev.reason.message : String(ev.reason));
      });
    });
  }

  try {
    const url = `${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}&session=e2e-concurrent-takeover`;
    await tab1.goto(url);
    await tab1.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
    });

    await tab1.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await tab1.keyboard.press('A');
    await tab1.keyboard.type(' + edit1', { delay: 5 });
    await tab1.keyboard.press('Escape');
    await tab1.waitForFunction(() => window.__slimvim?.activeText().includes('edit1'));
    await tab1.evaluate(() => window.__slimvim!.flushWal());

    await Promise.all([tab2.goto(url), tab3.goto(url)]);
    await Promise.all([
      tab2.waitForFunction(() => {
        const s = window.__slimvim;
        return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
      }),
      tab3.waitForFunction(() => {
        const s = window.__slimvim;
        return Boolean(s && s.isReady() && s.isConnected() && s.activeUri()?.startsWith('file://'));
      }),
    ]);

    expect(await tab2.evaluate(() => window.__slimvim!.isReadOnly())).toBe(true);
    expect(await tab3.evaluate(() => window.__slimvim!.isReadOnly())).toBe(true);

    // Concurrent takeOver() from tab2 and tab3 must both settle without hanging
    const results = await Promise.race([
      Promise.all([
        tab2.evaluate(() => window.__slimvim!.takeOver()),
        tab3.evaluate(() => window.__slimvim!.takeOver()),
      ]),
      new Promise<'timeout'>((resolve) => setTimeout(() => resolve('timeout'), 8000)),
    ]);

    expect(results).not.toBe('timeout');
    await tab1.waitForFunction(() => window.__slimvim?.isReadOnly() === true);

    const readOnlyStates = await Promise.all([
      tab1.evaluate(() => window.__slimvim!.isReadOnly()),
      tab2.evaluate(() => window.__slimvim!.isReadOnly()),
      tab3.evaluate(() => window.__slimvim!.isReadOnly()),
    ]);
    expect(readOnlyStates.filter((ro) => !ro)).toHaveLength(1);
    await expect(tab2.locator('#takeover-btn')).toBeEnabled();
    await expect(tab3.locator('#takeover-btn')).toBeEnabled();

    for (const p of [tab1, tab2, tab3]) {
      const reasons = await p.evaluate(
        () => (window as unknown as { __unhandledRejections?: string[] }).__unhandledRejections ?? [],
      );
      unhandledRejections.push(...reasons);
    }

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(unhandledRejections).toEqual([]);
  } finally {
    await tab3.close();
    await tab2.close();
    await tab1.close();
    await daemon.stop();
  }
});
