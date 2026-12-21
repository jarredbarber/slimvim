export type WalBackendKind = 'opfs' | 'indexeddb' | 'none';

export type WalBackendPreference = 'auto' | 'opfs' | 'indexeddb';

export type WalOpKind = 'snapshot' | 'tx' | 'clear';

export interface WalOpMeta {
  kind: WalOpKind;
  uri: string;
}

export interface WalReplayReport {
  restored_uris: string[];
  active_uri: string | null;
  applied_tx_count: number;
  had_corrupt_tail: boolean;
  truncated_tail_bytes: number;
}

export type WalWorkerRequest =
  | {
      id: number;
      type: 'init';
      sessionId: string;
      readOnly: boolean;
      preferredBackend: WalBackendPreference;
    }
  | { id: number; type: 'setMode'; readOnly: boolean }
  | { id: number; type: 'writeSnapshot'; uri: string; frameBytes: Uint8Array }
  | { id: number; type: 'appendTx'; uri: string; frameBytes: Uint8Array }
  | { id: number; type: 'clearBuffer'; uri: string }
  | { id: number; type: 'flush' }
  | { id: number; type: 'loadSession' }
  | { id: number; type: 'dispose' };

export type WalWorkerResponse =
  | {
      id: number;
      ok: true;
      backend: WalBackendKind;
      walBytes?: Uint8Array;
    }
  | {
      id: number;
      ok: false;
      error: string;
    };
