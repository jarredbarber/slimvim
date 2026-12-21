import type {
  WalBackendKind,
  WalBackendPreference,
  WalWorkerRequest,
  WalWorkerResponse,
} from './walTypes';

interface PendingRpc {
  resolve: (resp: Extract<WalWorkerResponse, { ok: true }>) => void;
  reject: (err: Error) => void;
}

export class WalClient {
  private readonly worker: Worker;
  private nextId = 1;
  private readonly pending = new Map<number, PendingRpc>();
  private backendKind: WalBackendKind = 'none';
  private disposed = false;

  private readonly onPageHide = (): void => {
    void this.flush().catch(() => {});
  };

  private readonly onVisibilityChange = (): void => {
    if (document.visibilityState === 'hidden') {
      void this.flush().catch(() => {});
    }
  };

  constructor(worker?: Worker) {
    this.worker =
      worker ??
      new Worker(new URL('./walWorker.ts', import.meta.url), {
        type: 'module',
      });

    this.worker.addEventListener('message', (ev: MessageEvent<WalWorkerResponse>) => {
      const resp = ev.data;
      const entry = this.pending.get(resp.id);
      if (!entry) return;
      this.pending.delete(resp.id);
      if (resp.ok) {
        this.backendKind = resp.backend;
        entry.resolve(resp);
      } else {
        entry.reject(new Error(resp.error));
      }
    });

    this.worker.addEventListener('error', (ev) => {
      const err = new Error(ev.message || 'WAL worker error');
      for (const [id, entry] of this.pending) {
        this.pending.delete(id);
        entry.reject(err);
      }
    });

    if (typeof window !== 'undefined') {
      window.addEventListener('pagehide', this.onPageHide);
    }
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', this.onVisibilityChange);
    }
  }

  getBackendKind(): WalBackendKind {
    return this.backendKind;
  }

  private send(
    reqWithoutId:
      | Omit<Extract<WalWorkerRequest, { type: 'init' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'setMode' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'writeSnapshot' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'appendTx' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'clearBuffer' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'flush' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'loadSession' }>, 'id'>
      | Omit<Extract<WalWorkerRequest, { type: 'dispose' }>, 'id'>,
    transfer: Transferable[] = [],
  ): Promise<Extract<WalWorkerResponse, { ok: true }>> {
    if (this.disposed) {
      return Promise.reject(new Error('WalClient is disposed'));
    }
    const id = this.nextId;
    this.nextId += 1;
    const req = { id, ...reqWithoutId } as WalWorkerRequest;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker.postMessage(req, transfer);
    });
  }

  async init(
    sessionId: string,
    readOnly: boolean,
    preferredBackend: WalBackendPreference = 'auto',
  ): Promise<WalBackendKind> {
    const resp = await this.send({
      type: 'init',
      sessionId,
      readOnly,
      preferredBackend,
    });
    return resp.backend;
  }

  async setReadOnly(readOnly: boolean): Promise<WalBackendKind> {
    const resp = await this.send({ type: 'setMode', readOnly });
    return resp.backend;
  }

  writeSnapshot(uri: string, frameBytes: Uint8Array): Promise<void> {
    const copy = frameBytes.slice();
    return this.send({ type: 'writeSnapshot', uri, frameBytes: copy }, [copy.buffer]).then(() => {});
  }

  appendTx(uri: string, frameBytes: Uint8Array): Promise<void> {
    const copy = frameBytes.slice();
    return this.send({ type: 'appendTx', uri, frameBytes: copy }, [copy.buffer]).then(() => {});
  }

  async clearBuffer(uri: string): Promise<void> {
    await this.send({ type: 'clearBuffer', uri });
  }

  async flush(): Promise<void> {
    await this.send({ type: 'flush' });
  }

  async loadSession(): Promise<Uint8Array> {
    const resp = await this.send({ type: 'loadSession' });
    return resp.walBytes ?? new Uint8Array(0);
  }

  async dispose(): Promise<void> {
    if (this.disposed) return;
    if (typeof window !== 'undefined') {
      window.removeEventListener('pagehide', this.onPageHide);
    }
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', this.onVisibilityChange);
    }
    try {
      await this.send({ type: 'dispose' });
    } catch {
      // Ignore worker shutdown errors
    }
    this.disposed = true;
    this.worker.terminate();
  }
}
