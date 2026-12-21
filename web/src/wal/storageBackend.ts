import type { WalBackendPreference } from './walTypes';

export interface SyncAccessHandleLike {
  getSize(): number;
  read(buffer: ArrayBufferView, options?: { at?: number }): number;
  write(buffer: ArrayBufferView, options?: { at?: number }): number;
  truncate(newSize: number): void;
  flush(): void;
  close(): void;
}

interface OpfsFileHandleLike {
  getFile(): Promise<File>;
  createSyncAccessHandle?: () => Promise<SyncAccessHandleLike>;
}

interface OpfsDirectoryHandleLike {
  getDirectoryHandle(name: string, options?: { create?: boolean }): Promise<OpfsDirectoryHandleLike>;
  getFileHandle(name: string, options?: { create?: boolean }): Promise<OpfsFileHandleLike>;
}

export interface WalStorageBackend {
  readonly kind: 'opfs' | 'indexeddb';
  setReadOnly(readOnly: boolean): Promise<void>;
  writeSnapshot(uri: string, frameBytes: Uint8Array): Promise<void>;
  appendTx(uri: string, frameBytes: Uint8Array): Promise<void>;
  clearBuffer(uri: string): Promise<void>;
  flush(): Promise<void>;
  loadSessionBytes(): Promise<Uint8Array>;
  close(): Promise<void>;
}

const WAL_MAGIC = [0x53, 0x56, 0x57, 0x4c] as const; // "SVWL"
const WAL_VERSION = 1;
const WAL_HEADER_LEN = 14;
const WAL_DIR_NAME = 'slimvim-wal';
const IDB_NAME = 'slimvim-wal-db';
const IDB_VERSION = 1;
const IDB_STORE = 'wal_entries';

function sanitizeSessionFileName(sessionId: string): string {
  const safe = sessionId.replace(/[^a-zA-Z0-9._-]/g, '_');
  return `${safe || 'default'}.wal`;
}

export function crc32Ieee(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i += 1) {
    crc ^= bytes[i];
    for (let b = 0; b < 8; b += 1) {
      const mask = -(crc & 1);
      crc = (crc >>> 1) ^ (0xedb88320 & mask);
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

interface ParsedFrameSlice {
  uri: string;
  kind: 'snapshot' | 'tx' | 'clear';
  frameBytes: Uint8Array;
}

function parseWalFramesForIndex(bytes: Uint8Array): {
  frames: ParsedFrameSlice[];
  validBytes: number;
} {
  const frames: ParsedFrameSlice[] = [];
  const decoder = new TextDecoder();
  let offset = 0;

  while (offset + WAL_HEADER_LEN <= bytes.length) {
    if (
      bytes[offset] !== WAL_MAGIC[0] ||
      bytes[offset + 1] !== WAL_MAGIC[1] ||
      bytes[offset + 2] !== WAL_MAGIC[2] ||
      bytes[offset + 3] !== WAL_MAGIC[3] ||
      bytes[offset + 4] !== WAL_VERSION
    ) {
      break;
    }

    const view = new DataView(bytes.buffer, bytes.byteOffset + offset, WAL_HEADER_LEN);
    const payloadLen = view.getUint32(6, true);
    const expectedCrc = view.getUint32(10, true);
    const payloadStart = offset + WAL_HEADER_LEN;
    const payloadEnd = payloadStart + payloadLen;
    if (payloadEnd > bytes.length) {
      break;
    }

    const payload = bytes.subarray(payloadStart, payloadEnd);
    if (crc32Ieee(payload) !== expectedCrc) {
      break;
    }

    try {
      const parsed = JSON.parse(decoder.decode(payload)) as {
        Snapshot?: { uri?: string };
        Tx?: { uri?: string };
        Clear?: { uri?: string };
      };
      const frameBytes = bytes.slice(offset, payloadEnd);
      if (parsed.Snapshot?.uri) {
        frames.push({ uri: parsed.Snapshot.uri, kind: 'snapshot', frameBytes });
      } else if (parsed.Tx?.uri) {
        frames.push({ uri: parsed.Tx.uri, kind: 'tx', frameBytes });
      } else if (parsed.Clear?.uri) {
        frames.push({ uri: parsed.Clear.uri, kind: 'clear', frameBytes });
      } else {
        break;
      }
    } catch {
      break;
    }

    offset = payloadEnd;
  }

  return { frames, validBytes: offset };
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) {
    total += chunk.byteLength;
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

export class OpfsSyncWalBackend implements WalStorageBackend {
  readonly kind = 'opfs' as const;
  private readonly fileHandle: OpfsFileHandleLike;
  private syncHandle: SyncAccessHandleLike | null;
  private readOnly: boolean;
  private writeOffset = 0;
  private readonly activeBuffers = new Map<string, Uint8Array[]>();

  private constructor(
    fileHandle: OpfsFileHandleLike,
    syncHandle: SyncAccessHandleLike | null,
    readOnly: boolean,
  ) {
    this.fileHandle = fileHandle;
    this.syncHandle = syncHandle;
    this.readOnly = readOnly;
    if (this.syncHandle) {
      this.hydrateFromSyncHandle();
    }
  }

  static async open(sessionId: string, readOnly: boolean): Promise<OpfsSyncWalBackend> {
    const storage = globalThis.navigator?.storage as
      | { getDirectory?: () => Promise<OpfsDirectoryHandleLike> }
      | undefined;
    if (!storage || typeof storage.getDirectory !== 'function') {
      throw new Error('OPFS navigator.storage.getDirectory is unavailable');
    }

    const rootDir = await storage.getDirectory();
    const walDir = await rootDir.getDirectoryHandle(WAL_DIR_NAME, { create: true });
    const fileHandle = await walDir.getFileHandle(sanitizeSessionFileName(sessionId), {
      create: true,
    });

    if (typeof fileHandle.createSyncAccessHandle !== 'function') {
      throw new Error('OPFS FileSystemSyncAccessHandle is unavailable');
    }

    let syncHandle: SyncAccessHandleLike | null = null;
    if (!readOnly) {
      syncHandle = await fileHandle.createSyncAccessHandle();
    }

    return new OpfsSyncWalBackend(fileHandle, syncHandle, readOnly);
  }

  private hydrateFromSyncHandle(): void {
    if (!this.syncHandle) return;
    this.activeBuffers.clear();
    const size = this.syncHandle.getSize();
    if (size === 0) {
      this.writeOffset = 0;
      return;
    }

    const buf = new Uint8Array(size);
    this.syncHandle.read(buf, { at: 0 });
    const { frames, validBytes } = parseWalFramesForIndex(buf);

    for (const frame of frames) {
      if (frame.kind === 'snapshot') {
        this.activeBuffers.set(frame.uri, [frame.frameBytes]);
      } else if (frame.kind === 'tx') {
        const list = this.activeBuffers.get(frame.uri);
        if (list) {
          list.push(frame.frameBytes);
        }
      } else if (frame.kind === 'clear') {
        this.activeBuffers.delete(frame.uri);
      }
    }

    if (validBytes < size) {
      this.syncHandle.truncate(validBytes);
      this.syncHandle.flush();
    }
    this.writeOffset = validBytes;
  }

  private rewriteCompacted(): void {
    if (!this.syncHandle) {
      throw new Error('Cannot compact OPFS WAL without active SyncAccessHandle');
    }
    const chunks: Uint8Array[] = [];
    for (const list of this.activeBuffers.values()) {
      for (const frame of list) {
        chunks.push(frame);
      }
    }
    if (chunks.length === 0) {
      this.syncHandle.truncate(0);
      this.writeOffset = 0;
      this.syncHandle.flush();
      return;
    }
    const merged = concatChunks(chunks);
    this.syncHandle.write(merged, { at: 0 });
    this.syncHandle.truncate(merged.byteLength);
    this.writeOffset = merged.byteLength;
    this.syncHandle.flush();
  }

  async setReadOnly(readOnly: boolean): Promise<void> {
    if (this.readOnly === readOnly) {
      return;
    }
    this.readOnly = readOnly;
    if (readOnly) {
      if (this.syncHandle) {
        this.syncHandle.flush();
        this.syncHandle.close();
        this.syncHandle = null;
      }
      return;
    }

    if (!this.syncHandle) {
      if (typeof this.fileHandle.createSyncAccessHandle !== 'function') {
        throw new Error('OPFS FileSystemSyncAccessHandle is unavailable');
      }
      this.syncHandle = await this.fileHandle.createSyncAccessHandle();
      this.hydrateFromSyncHandle();
    }
  }

  async writeSnapshot(uri: string, frameBytes: Uint8Array): Promise<void> {
    if (this.readOnly || !this.syncHandle) {
      throw new Error('WAL writer is read-only');
    }
    const copy = frameBytes.slice();
    const hadExisting = this.activeBuffers.has(uri);
    this.activeBuffers.set(uri, [copy]);
    if (hadExisting) {
      this.rewriteCompacted();
      return;
    }
    this.syncHandle.write(copy, { at: this.writeOffset });
    this.writeOffset += copy.byteLength;
  }

  async appendTx(uri: string, frameBytes: Uint8Array): Promise<void> {
    if (this.readOnly || !this.syncHandle) {
      throw new Error('WAL writer is read-only');
    }
    const copy = frameBytes.slice();
    const list = this.activeBuffers.get(uri) ?? [];
    list.push(copy);
    this.activeBuffers.set(uri, list);
    this.syncHandle.write(copy, { at: this.writeOffset });
    this.writeOffset += copy.byteLength;
  }

  async clearBuffer(uri: string): Promise<void> {
    if (this.readOnly || !this.syncHandle) {
      throw new Error('WAL writer is read-only');
    }
    if (!this.activeBuffers.delete(uri)) {
      if (this.writeOffset > 0 && this.activeBuffers.size === 0) {
        this.rewriteCompacted();
      }
      return;
    }
    this.rewriteCompacted();
  }

  async flush(): Promise<void> {
    if (this.syncHandle) {
      this.syncHandle.flush();
    }
  }

  async loadSessionBytes(): Promise<Uint8Array> {
    if (this.syncHandle) {
      const size = this.syncHandle.getSize();
      if (size === 0) return new Uint8Array(0);
      const out = new Uint8Array(size);
      this.syncHandle.read(out, { at: 0 });
      return out;
    }

    try {
      const file = await this.fileHandle.getFile();
      const buf = await file.arrayBuffer();
      return new Uint8Array(buf);
    } catch {
      // If writer holds exclusive SyncAccessHandle, read-only tab receives snapshot via BroadcastChannel.
      return new Uint8Array(0);
    }
  }

  async close(): Promise<void> {
    if (this.syncHandle) {
      this.syncHandle.flush();
      this.syncHandle.close();
      this.syncHandle = null;
    }
  }
}

interface IndexedDbWalRecord {
  id?: number;
  sessionId: string;
  uri: string;
  kind: 'snapshot' | 'tx';
  frame: Uint8Array;
}

export class IndexedDbWalBackend implements WalStorageBackend {
  readonly kind = 'indexeddb' as const;
  private readonly db: IDBDatabase;
  private readonly sessionId: string;
  private readOnly: boolean;

  private constructor(db: IDBDatabase, sessionId: string, readOnly: boolean) {
    this.db = db;
    this.sessionId = sessionId;
    this.readOnly = readOnly;
  }

  static open(
    sessionId: string,
    readOnly: boolean,
    idbFactory: IDBFactory | undefined = globalThis.indexedDB,
  ): Promise<IndexedDbWalBackend> {
    if (!idbFactory) {
      return Promise.reject(new Error('IndexedDB is unavailable'));
    }

    return new Promise((resolve, reject) => {
      const req = idbFactory.open(IDB_NAME, IDB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(IDB_STORE)) {
          const store = db.createObjectStore(IDB_STORE, {
            keyPath: 'id',
            autoIncrement: true,
          });
          store.createIndex('by_session', 'sessionId', { unique: false });
          store.createIndex('by_session_uri', ['sessionId', 'uri'], { unique: false });
        }
      };
      req.onsuccess = () => {
        resolve(new IndexedDbWalBackend(req.result, sessionId, readOnly));
      };
      req.onerror = () => {
        reject(req.error ?? new Error('Failed to open IndexedDB WAL'));
      };
    });
  }

  async setReadOnly(readOnly: boolean): Promise<void> {
    this.readOnly = readOnly;
  }

  private runReadWrite(work: (store: IDBObjectStore) => void): Promise<void> {
    if (this.readOnly) {
      return Promise.reject(new Error('WAL writer is read-only'));
    }
    return new Promise((resolve, reject) => {
      const tx = this.db.transaction(IDB_STORE, 'readwrite');
      const store = tx.objectStore(IDB_STORE);
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      work(store);
    });
  }

  private deleteUriEntries(store: IDBObjectStore, uri: string, thenAdd?: IndexedDbWalRecord): void {
    const index = store.index('by_session_uri');
    const range = IDBKeyRange.only([this.sessionId, uri]);
    const cursorReq = index.openCursor(range);
    cursorReq.onsuccess = () => {
      const cursor = cursorReq.result;
      if (cursor) {
        cursor.delete();
        cursor.continue();
      } else if (thenAdd) {
        store.add(thenAdd);
      }
    };
  }

  async writeSnapshot(uri: string, frameBytes: Uint8Array): Promise<void> {
    const copy = frameBytes.slice();
    await this.runReadWrite((store) => {
      this.deleteUriEntries(store, uri, {
        sessionId: this.sessionId,
        uri,
        kind: 'snapshot',
        frame: copy,
      });
    });
  }

  async appendTx(uri: string, frameBytes: Uint8Array): Promise<void> {
    const copy = frameBytes.slice();
    await this.runReadWrite((store) => {
      store.add({
        sessionId: this.sessionId,
        uri,
        kind: 'tx',
        frame: copy,
      } satisfies IndexedDbWalRecord);
    });
  }

  async clearBuffer(uri: string): Promise<void> {
    await this.runReadWrite((store) => {
      this.deleteUriEntries(store, uri);
    });
  }

  async flush(): Promise<void> {
    // Each IndexedDB write runs in its own auto-committed readwrite transaction.
  }

  loadSessionBytes(): Promise<Uint8Array> {
    return new Promise((resolve, reject) => {
      const tx = this.db.transaction(IDB_STORE, 'readonly');
      const store = tx.objectStore(IDB_STORE);
      const index = store.index('by_session');
      const req = index.getAll(IDBKeyRange.only(this.sessionId));
      req.onsuccess = () => {
        const rows = (req.result as IndexedDbWalRecord[] | undefined) ?? [];
        rows.sort((a, b) => (a.id ?? 0) - (b.id ?? 0));
        const chunks = rows.map((r) => (r.frame instanceof Uint8Array ? r.frame : new Uint8Array(r.frame)));
        resolve(concatChunks(chunks));
      };
      req.onerror = () => {
        reject(req.error ?? new Error('Failed to load IndexedDB WAL session'));
      };
    });
  }

  async close(): Promise<void> {
    this.db.close();
  }
}

export async function createWalBackend(options: {
  sessionId: string;
  readOnly: boolean;
  preferredBackend: WalBackendPreference;
}): Promise<WalStorageBackend> {
  if (options.preferredBackend === 'indexeddb') {
    return IndexedDbWalBackend.open(options.sessionId, options.readOnly);
  }

  try {
    return await OpfsSyncWalBackend.open(options.sessionId, options.readOnly);
  } catch (err) {
    if (options.preferredBackend === 'opfs') {
      throw err;
    }
    return IndexedDbWalBackend.open(options.sessionId, options.readOnly);
  }
}
