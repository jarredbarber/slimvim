type ChannelMessage =
  | { type: 'takeover-request'; senderId: string; requestId: string }
  | { type: 'takeover-released'; senderId: string; requestId: string }
  | { type: 'sync-wal-request'; senderId: string; requestId: string }
  | {
      type: 'sync-wal-response';
      senderId: string;
      targetId: string;
      requestId: string;
      walBytes: Uint8Array;
    };

function generateTabId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

export interface SessionLockCallbacks {
  onOwnershipChange: (isOwner: boolean) => void;
  onBeforeRelease?: () => Promise<void>;
  onSyncWalRequest?: () => Promise<Uint8Array | null>;
}

export class SessionLockManager {
  private readonly lockName: string;
  private readonly tabId: string;
  private readonly channel: BroadcastChannel | null;
  private readonly callbacks: SessionLockCallbacks;
  private owner = false;
  private releaseResolver: (() => void) | null = null;
  private pendingSyncResolvers = new Map<string, (bytes: Uint8Array | null) => void>();
  private disposed = false;

  constructor(sessionId: string, callbacks: SessionLockCallbacks) {
    this.lockName = `slimvim:wal-session:${sessionId}`;
    this.tabId = generateTabId();
    this.callbacks = callbacks;
    this.channel =
      typeof BroadcastChannel !== 'undefined'
        ? new BroadcastChannel(`slimvim:wal-channel:${sessionId}`)
        : null;

    if (this.channel) {
      this.channel.addEventListener('message', (ev: MessageEvent<ChannelMessage>) => {
        void this.handleChannelMessage(ev.data);
      });
    }
  }

  isOwner(): boolean {
    return this.owner;
  }

  async acquireInitial(): Promise<boolean> {
    if (typeof navigator === 'undefined' || !navigator.locks) {
      this.owner = true;
      return true;
    }

    return new Promise<boolean>((resolve) => {
      let resolved = false;
      void navigator.locks
        .request(this.lockName, { ifAvailable: true }, async (lock) => {
          if (!lock) {
            this.owner = false;
            if (!resolved) {
              resolved = true;
              resolve(false);
            }
            return;
          }

          this.owner = true;
          const holdPromise = new Promise<void>((res) => {
            this.releaseResolver = res;
          });
          if (!resolved) {
            resolved = true;
            resolve(true);
          }
          await holdPromise;
          this.owner = false;
        })
        .catch(() => {
          if (!resolved) {
            resolved = true;
            this.owner = false;
            resolve(false);
          }
        });
    });
  }

  async takeOver(): Promise<boolean> {
    if (this.disposed) return false;
    if (this.owner) return true;

    if (typeof navigator === 'undefined' || !navigator.locks) {
      this.owner = true;
      this.callbacks.onOwnershipChange(true);
      return true;
    }

    const requestId = generateTabId();
    this.channel?.postMessage({
      type: 'takeover-request',
      senderId: this.tabId,
      requestId,
    } satisfies ChannelMessage);

    return new Promise<boolean>((resolve) => {
      let resolved = false;
      void navigator.locks
        .request(this.lockName, { mode: 'exclusive' }, async (lock) => {
          if (!lock || this.disposed) {
            if (!resolved) {
              resolved = true;
              resolve(false);
            }
            return;
          }

          this.owner = true;
          const holdPromise = new Promise<void>((res) => {
            this.releaseResolver = res;
          });
          if (!resolved) {
            resolved = true;
            resolve(true);
          }
          await holdPromise;
          this.owner = false;
        })
        .catch(() => {
          if (!resolved) {
            resolved = true;
            resolve(false);
          }
        });
    });
  }

  async requestWalSnapshotFromOwner(timeoutMs = 250): Promise<Uint8Array | null> {
    if (this.owner || !this.channel || this.disposed) {
      return null;
    }
    const requestId = generateTabId();
    return new Promise<Uint8Array | null>((resolve) => {
      const timer = setTimeout(() => {
        this.pendingSyncResolvers.delete(requestId);
        resolve(null);
      }, timeoutMs);

      this.pendingSyncResolvers.set(requestId, (bytes) => {
        clearTimeout(timer);
        resolve(bytes);
      });

      this.channel?.postMessage({
        type: 'sync-wal-request',
        senderId: this.tabId,
        requestId,
      } satisfies ChannelMessage);
    });
  }

  private async handleChannelMessage(msg: ChannelMessage): Promise<void> {
    if (!msg || msg.senderId === this.tabId || this.disposed) {
      return;
    }

    if (msg.type === 'takeover-request' && this.owner) {
      this.owner = false;
      this.callbacks.onOwnershipChange(false);
      try {
        await this.callbacks.onBeforeRelease?.();
      } finally {
        const resolver = this.releaseResolver;
        this.releaseResolver = null;
        resolver?.();
        this.channel?.postMessage({
          type: 'takeover-released',
          senderId: this.tabId,
          requestId: msg.requestId,
        } satisfies ChannelMessage);
      }
      return;
    }

    if (msg.type === 'sync-wal-request' && this.owner) {
      const bytes = await this.callbacks.onSyncWalRequest?.();
      if (bytes && bytes.byteLength > 0) {
        this.channel?.postMessage({
          type: 'sync-wal-response',
          senderId: this.tabId,
          targetId: msg.senderId,
          requestId: msg.requestId,
          walBytes: bytes,
        } satisfies ChannelMessage);
      }
      return;
    }

    if (msg.type === 'sync-wal-response' && msg.targetId === this.tabId) {
      const resolver = this.pendingSyncResolvers.get(msg.requestId);
      if (resolver) {
        this.pendingSyncResolvers.delete(msg.requestId);
        resolver(msg.walBytes);
      }
    }
  }

  async dispose(): Promise<void> {
    if (this.disposed) return;
    this.disposed = true;
    if (this.owner) {
      this.owner = false;
      try {
        await this.callbacks.onBeforeRelease?.();
      } catch {
        // Ignore shutdown errors
      }
      const resolver = this.releaseResolver;
      this.releaseResolver = null;
      resolver?.();
    }
    this.channel?.close();
  }
}
