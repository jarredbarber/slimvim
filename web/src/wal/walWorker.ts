import { createWalBackend, IndexedDbWalBackend, type WalStorageBackend } from './storageBackend';
import type { WalBackendPreference, WalWorkerRequest, WalWorkerResponse } from './walTypes';

interface WorkerScopeLike {
  postMessage(message: WalWorkerResponse, transfer?: Transferable[]): void;
  addEventListener(type: 'message', listener: (ev: MessageEvent<WalWorkerRequest>) => void): void;
}

const workerScope = self as unknown as WorkerScopeLike;

let backend: WalStorageBackend | null = null;
let currentSessionId = 'default';
let currentPreferredBackend: WalBackendPreference = 'auto';
let queue: Promise<void> = Promise.resolve();

async function handleRequest(req: WalWorkerRequest): Promise<WalWorkerResponse> {
  switch (req.type) {
    case 'init': {
      if (backend) {
        await backend.close();
        backend = null;
      }
      currentSessionId = req.sessionId;
      currentPreferredBackend = req.preferredBackend;
      backend = await createWalBackend({
        sessionId: req.sessionId,
        readOnly: req.readOnly,
        preferredBackend: req.preferredBackend,
      });
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'setMode': {
      if (!backend) {
        throw new Error('WAL worker not initialized');
      }
      try {
        await backend.setReadOnly(req.readOnly);
      } catch (err) {
        if (currentPreferredBackend === 'auto' && backend.kind === 'opfs' && !req.readOnly) {
          await backend.close();
          backend = await IndexedDbWalBackend.open(currentSessionId, false);
        } else {
          throw err;
        }
      }
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'writeSnapshot': {
      if (!backend) {
        throw new Error('WAL worker not initialized');
      }
      await backend.writeSnapshot(req.uri, req.frameBytes);
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'appendTx': {
      if (!backend) {
        throw new Error('WAL worker not initialized');
      }
      await backend.appendTx(req.uri, req.frameBytes);
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'clearBuffer': {
      if (!backend) {
        throw new Error('WAL worker not initialized');
      }
      await backend.clearBuffer(req.uri);
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'flush': {
      if (!backend) {
        return { id: req.id, ok: true, backend: 'none' };
      }
      await backend.flush();
      return { id: req.id, ok: true, backend: backend.kind };
    }
    case 'loadSession': {
      if (!backend) {
        throw new Error('WAL worker not initialized');
      }
      const walBytes = await backend.loadSessionBytes();
      return { id: req.id, ok: true, backend: backend.kind, walBytes };
    }
    case 'dispose': {
      if (backend) {
        await backend.close();
        backend = null;
      }
      return { id: req.id, ok: true, backend: 'none' };
    }
  }
}

workerScope.addEventListener('message', (ev) => {
  const req = ev.data;
  queue = queue.then(async () => {
    try {
      const resp = await handleRequest(req);
      if (resp.ok && resp.walBytes) {
        const copy = resp.walBytes.slice();
        resp.walBytes = copy;
        workerScope.postMessage(resp, [copy.buffer]);
      } else {
        workerScope.postMessage(resp);
      }
    } catch (err) {
      workerScope.postMessage({
        id: req.id,
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  });
});
