export interface BaseRevision {
  byte_len: number;
  sha256: string;
}

export interface FileMetadata {
  uri: string;
  byte_len: number;
  modified_unix_ms: number | null;
  base_revision: BaseRevision | null;
  is_dir: boolean;
  readonly: boolean;
}

export interface ConflictInfo {
  uri: string;
  expected_base: BaseRevision | null;
  current_base: BaseRevision | null;
  exists: boolean;
  message: string;
}

export interface ProtocolError {
  code: string;
  message: string;
  retryable: boolean;
}

export interface ReadResult {
  uri: string;
  content: string;
  base_revision: BaseRevision;
  metadata: FileMetadata;
}

export interface WriteCasOkResult {
  uri: string;
  base_revision: BaseRevision;
  metadata: FileMetadata;
}

export interface ListResult {
  uri: string;
  entries: FileMetadata[];
}

export type SystemRequestPayload =
  | { method: 'stat'; params: { uri: string } }
  | { method: 'read'; params: { uri: string } }
  | { method: 'write_cas'; params: { uri: string; expected_base: BaseRevision | null; content: string } }
  | { method: 'list'; params: { uri: string; recursive: boolean } }
  | { method: 'watch'; params: { uri: string; recursive: boolean } }
  | { method: 'unwatch'; params: { uri: string } };

export interface SystemRequestEnvelope {
  jsonrpc: string;
  id: number | string;
  method: string;
  params: Record<string, unknown>;
}

export interface LspStreamChunkPayload {
  stream_id: number;
  payload: string;
  is_stderr: boolean;
}

export interface LspStreamExitPayload {
  stream_id: number;
  exit_code: number | null;
  reason: string | null;
}

export type SystemResponseEnvelope =
  | { jsonrpc: string; id: number | string | null; kind: 'stat'; result: FileMetadata }
  | { jsonrpc: string; id: number | string | null; kind: 'read'; result: ReadResult }
  | { jsonrpc: string; id: number | string | null; kind: 'write_cas_ok'; result: WriteCasOkResult }
  | { jsonrpc: string; id: number | string | null; kind: 'write_cas_conflict'; result: ConflictInfo }
  | { jsonrpc: string; id: number | string | null; kind: 'list'; result: ListResult }
  | { jsonrpc: string; id: number | string | null; kind: 'watch_ack'; result: { uri: string } }
  | { jsonrpc: string; id: number | string | null; kind: 'unwatch_ack'; result: { uri: string } }
  | { jsonrpc: string; id: number | string | null; kind: 'watch_event'; result: unknown }
  | { jsonrpc: string; id: number | string | null; kind: 'lsp_stream_started'; result: { stream_id: number } }
  | { jsonrpc: string; id: number | string | null; kind: 'lsp_stream_chunk'; result: LspStreamChunkPayload }
  | { jsonrpc: string; id: number | string | null; kind: 'lsp_stream_canceled'; result: { stream_id: number } }
  | { jsonrpc: string; id: number | string | null; kind: 'lsp_stream_exit'; result: LspStreamExitPayload }
  | { jsonrpc: string; id: number | string | null; kind: 'config'; result: unknown }
  | { jsonrpc: string; id: number | string | null; kind: 'canceled'; result: { target_id: number | string } }
  | { jsonrpc: string; id: number | string | null; kind: 'error'; result: ProtocolError };

interface PendingRequest {
  resolve: (env: SystemResponseEnvelope) => void;
  reject: (err: Error) => void;
}

export class SystemClient {
  private readonly url: string;
  private ws: WebSocket | null = null;
  private nextId = 1;
  private readonly pending = new Map<string | number, PendingRequest>();
  private readonly onStatusChange?: (connected: boolean, error?: string) => void;
  private readonly onWatchEvent?: (envelope: SystemResponseEnvelope) => void;
  private readonly onSystemResponse?: (envelope: SystemResponseEnvelope) => void;
  private closedByCaller = false;

  constructor(options: {
    url: string;
    onStatusChange?: (connected: boolean, error?: string) => void;
    onWatchEvent?: (envelope: SystemResponseEnvelope) => void;
    onSystemResponse?: (envelope: SystemResponseEnvelope) => void;
  }) {
    this.url = options.url;
    this.onStatusChange = options.onStatusChange;
    this.onWatchEvent = options.onWatchEvent;
    this.onSystemResponse = options.onSystemResponse;
  }

  isConnected(): boolean {
    return this.ws !== null && this.ws.readyState === WebSocket.OPEN;
  }

  connect(): Promise<void> {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      return Promise.resolve();
    }
    this.closedByCaller = false;

    return new Promise<void>((resolve, reject) => {
      const ws = new WebSocket(this.url);
      this.ws = ws;
      let settled = false;

      ws.addEventListener('open', () => {
        if (!settled) {
          settled = true;
          this.onStatusChange?.(true);
          resolve();
        }
      });

      ws.addEventListener('message', (ev) => {
        if (typeof ev.data !== 'string') return;
        let parsed: SystemResponseEnvelope;
        try {
          parsed = JSON.parse(ev.data) as SystemResponseEnvelope;
        } catch {
          return;
        }
        if (parsed.kind === 'watch_event') {
          this.onWatchEvent?.(parsed);
          return;
        }
        if (parsed.id !== null && parsed.id !== undefined) {
          const entry = this.pending.get(parsed.id);
          if (entry) {
            this.pending.delete(parsed.id);
            entry.resolve(parsed);
            return;
          }
        }
        this.onSystemResponse?.(parsed);
      });

      ws.addEventListener('error', () => {
        const err = new Error(`WebSocket connection failed: ${this.url}`);
        this.onStatusChange?.(false, err.message);
        if (!settled) {
          settled = true;
          reject(err);
        }
      });

      ws.addEventListener('close', () => {
        this.ws = null;
        this.onStatusChange?.(false);
        for (const [id, entry] of this.pending) {
          this.pending.delete(id);
          entry.reject(new Error('WebSocket closed before response arrived'));
        }
        if (!settled && !this.closedByCaller) {
          settled = true;
          reject(new Error('WebSocket closed during handshake'));
        }
      });
    });
  }

  async request(method: string, params?: Record<string, unknown>): Promise<SystemResponseEnvelope> {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      throw new Error('SystemClient is not connected');
    }
    const id = `web-${this.nextId}`;
    this.nextId += 1;

    return new Promise<SystemResponseEnvelope>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      const payload: Record<string, unknown> = {
        jsonrpc: '2.0',
        id,
        method,
      };
      if (params !== undefined) {
        payload.params = params;
      }
      this.ws?.send(JSON.stringify(payload));
    });
  }

  async sendEnvelope(envelope: SystemRequestEnvelope): Promise<SystemResponseEnvelope> {
    const resp = await this.request(envelope.method, envelope.params);
    return { ...resp, id: envelope.id };
  }

  sendRawEnvelope(envelope: unknown): void {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return;
    }
    this.ws.send(JSON.stringify(envelope));
  }

  async watch(uri: string, recursive = true): Promise<string> {
    const resp = await this.request('watch', { uri, recursive });
    if (resp.kind === 'watch_ack') {
      return resp.result.uri;
    }
    if (resp.kind === 'error') {
      throw new Error(`${resp.result.code}: ${resp.result.message}`);
    }
    throw new Error(`Unexpected response kind for watch: ${resp.kind}`);
  }

  async read(uri: string): Promise<ReadResult> {
    const resp = await this.request('read', { uri });
    if (resp.kind === 'read') {
      return resp.result;
    }
    if (resp.kind === 'error') {
      throw new Error(`${resp.result.code}: ${resp.result.message}`);
    }
    throw new Error(`Unexpected response kind for read: ${resp.kind}`);
  }

  async writeCas(
    uri: string,
    expectedBase: BaseRevision | null,
    content: string,
  ): Promise<
    | { ok: true; result: WriteCasOkResult }
    | { ok: false; conflict: ConflictInfo }
  > {
    const resp = await this.request('write_cas', {
      uri,
      expected_base: expectedBase,
      content,
    });
    if (resp.kind === 'write_cas_ok') {
      return { ok: true, result: resp.result };
    }
    if (resp.kind === 'write_cas_conflict') {
      return { ok: false, conflict: resp.result };
    }
    if (resp.kind === 'error') {
      throw new Error(`${resp.result.code}: ${resp.result.message}`);
    }
    throw new Error(`Unexpected response kind for write_cas: ${resp.kind}`);
  }

  async list(uri: string, recursive = false): Promise<ListResult> {
    const resp = await this.request('list', { uri, recursive });
    if (resp.kind === 'list') {
      return resp.result;
    }
    if (resp.kind === 'error') {
      throw new Error(`${resp.result.code}: ${resp.result.message}`);
    }
    throw new Error(`Unexpected response kind for list: ${resp.kind}`);
  }

  close(): void {
    this.closedByCaller = true;
    this.ws?.close();
    this.ws = null;
  }
}
