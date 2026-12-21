import initWasm, { SlimVimEditor } from './wasm-pkg/slimvim_wasm';
import { encodeKeyboardEventToIntent } from './input/keyEncode';
import {
  SystemClient,
  type BaseRevision,
  type SystemRequestEnvelope,
  type SystemResponseEnvelope,
} from './net/systemClient';
import { normalizeDpr, WebGL2View } from './renderer/webgl2';
import {
  DomTouchView,
  shouldPreferDomTouchView,
  type DomTouchSnapshot,
} from './views/domTouchView';
import { ConflictModalController, type ConflictSnapshot } from './ui/conflictModal';
import { SessionLockManager } from './wal/sessionLock';
import { WalClient } from './wal/walClient';
import type {
  WalBackendKind,
  WalBackendPreference,
  WalOpMeta,
  WalReplayReport,
} from './wal/walTypes';

const DEFAULT_FONT_SIZE_CSS = 14;
const DEFAULT_LINE_HEIGHT = 1.25;
const PRIMARY_FONT_URL = '/fonts/JetBrainsMono-Regular.ttf';
const FALLBACK_FONT_URL = '/fonts/SymbolsNerdFontMono-Regular.ttf';

interface HealthPayload {
  status: string;
  workspace_root: string;
}

export interface OverlayItemDto {
  id: string;
  label: string;
  detail: string | null;
}

export interface OverlaySpecDto {
  id: string;
  kind: 'command_line' | 'picker' | 'modal' | 'popup';
  title: string;
  prompt: string;
  input: string;
  items: OverlayItemDto[];
  selected_index: number;
  captures_focus: boolean;
}

export interface DecorationDto {
  id: number;
  namespace: string;
  kind: unknown;
  start_byte: number;
  end_byte: number;
  label: string | null;
  style_token: string | null;
}

export interface SlimVimDebugHandle {
  isReady: () => boolean;
  isConnected: () => boolean;
  isWatching: () => boolean;
  activeUri: () => string | null;
  isDirty: () => boolean;
  isReadOnly: () => boolean;
  walBackend: () => WalBackendKind;
  baseRevisionJson: () => string | null;
  activeText: () => string;
  conflictSnapshot: () => ConflictSnapshot;
  openFile: (pathOrUri: string) => Promise<boolean>;
  cursorByte: () => number | null;
  cols: () => number;
  rows: () => number;
  cellWidth: () => number;
  cellHeight: () => number;
  bgCount: () => number;
  glyphCount: () => number;
  primitiveCount: () => number;
  overlayCount: () => number;
  getRowText: (row: number) => string;
  cursorRow: () => number | null;
  cursorCol: () => number | null;
  viewKind: () => 'webgl2' | 'dom-touch';
  setViewKind: (kind: 'webgl2' | 'dom-touch') => void;
  setThemeJson: (themeJson: string) => void;
  domTouchSnapshot: () => DomTouchSnapshot | null;
  undoNodeCount: () => number;
  fontUrlsFetched: () => string[];
  decorations: () => DecorationDto[];
  activeOverlay: () => OverlaySpecDto | null;
  statusMessage: () => string | null;
  dispatchCommand: (name: string, args?: string[]) => boolean;
  save: () => Promise<boolean>;
  flushWal: () => Promise<void>;
  takeOver: () => Promise<boolean>;
  discardRecovery: () => Promise<void>;
  triggerMemoryGrow: (pages: number) => { prevBytes: number; nextBytes: number };
  forceRender: () => void;
}

declare global {
  interface Window {
    __slimvim?: SlimVimDebugHandle;
  }
}

async function fetchFontBytes(url: string, required: boolean): Promise<Uint8Array | null> {
  const resp = await fetch(url);
  if (!resp.ok) {
    if (required) {
      throw new Error(`Failed to fetch font ${url}: HTTP ${resp.status}`);
    }
    return null;
  }
  const buf = await resp.arrayBuffer();
  return new Uint8Array(buf);
}

function toFileUri(pathOrUri: string): string {
  if (pathOrUri.startsWith('file://') || pathOrUri.startsWith('mem://')) {
    return pathOrUri;
  }
  const normalized = pathOrUri.startsWith('/') ? pathOrUri : `/${pathOrUri}`;
  return `file://${normalized}`;
}

export function inferLanguageId(uri: string): string | null {
  const slashIdx = uri.lastIndexOf('/');
  const fileName = slashIdx >= 0 ? uri.slice(slashIdx + 1) : uri;
  const dotIdx = fileName.lastIndexOf('.');
  if (dotIdx <= 0 || dotIdx === fileName.length - 1) {
    return null;
  }
  const ext = fileName.slice(dotIdx + 1).toLowerCase();
  switch (ext) {
    case 'rs':
      return 'rust';
    case 'ts':
      return 'typescript';
    case 'tsx':
      return 'tsx';
    case 'js':
    case 'jsx':
    case 'mjs':
    case 'cjs':
      return 'javascript';
    case 'py':
      return 'python';
    case 'lua':
      return 'lua';
    case 'json':
      return 'json';
    case 'toml':
      return 'toml';
    case 'sh':
    case 'bash':
      return 'bash';
    case 'md':
    case 'markdown':
      return 'markdown';
    default:
      return null;
  }
}

function parseBackendPreference(raw: string | null): WalBackendPreference {
  if (raw === 'opfs' || raw === 'indexeddb') {
    return raw;
  }
  return 'auto';
}

async function bootstrap(): Promise<void> {
  const appRoot = document.getElementById('app');
  const canvas = document.getElementById('editor-canvas') as HTMLCanvasElement | null;
  const domTouchRoot = document.getElementById('dom-touch-root');
  const viewToggleBtn = document.getElementById('view-toggle-btn') as HTMLButtonElement | null;
  const fileUriEl = document.getElementById('file-uri');
  const dirtyBadgeEl = document.getElementById('dirty-badge');
  const readonlyBadgeEl = document.getElementById('readonly-badge');
  const wsStatusEl = document.getElementById('ws-status');
  const saveBtn = document.getElementById('save-btn') as HTMLButtonElement | null;
  const readonlyBannerEl = document.getElementById('readonly-banner');
  const takeoverBtn = document.getElementById('takeover-btn') as HTMLButtonElement | null;
  const recoveryBannerEl = document.getElementById('recovery-banner');
  const recoveryBannerTextEl = document.getElementById('recovery-banner-text');
  const discardWalBtn = document.getElementById('discard-wal-btn') as HTMLButtonElement | null;
  const dismissRecoveryBtn = document.getElementById('dismiss-recovery-btn') as HTMLButtonElement | null;
  const lspOverlayEl = document.getElementById('lsp-overlay');

  if (!appRoot || !canvas) {
    throw new Error('Missing #app or #editor-canvas');
  }

  const params = new URLSearchParams(window.location.search);
  const requestedFile = params.get('file');
  const offline = params.get('offline') === '1';
  const sessionId = params.get('session') ?? 'default';
  const preferredBackend = parseBackendPreference(params.get('walBackend'));
  const viewParam = params.get('view');
  let activeViewKind: 'webgl2' | 'dom-touch' =
    viewParam === 'touch'
      ? 'dom-touch'
      : viewParam === 'webgl'
        ? 'webgl2'
        : shouldPreferDomTouchView()
          ? 'dom-touch'
          : 'webgl2';

  const fetchedFontUrls: string[] = [];
  const [wasmOut, primaryFont, fallbackFont] = await Promise.all([
    initWasm(),
    fetchFontBytes(PRIMARY_FONT_URL, true).then((b) => {
      if (b) fetchedFontUrls.push(PRIMARY_FONT_URL);
      return b;
    }),
    fetchFontBytes(FALLBACK_FONT_URL, false).then((b) => {
      if (b) fetchedFontUrls.push(FALLBACK_FONT_URL);
      return b;
    }),
  ]);

  if (!primaryFont) {
    throw new Error('Primary font missing');
  }

  const editor = new SlimVimEditor(
    primaryFont,
    fallbackFont ?? undefined,
    DEFAULT_FONT_SIZE_CSS,
    DEFAULT_LINE_HEIGHT,
    normalizeDpr(window.devicePixelRatio),
  );

  const view = new WebGL2View(canvas, wasmOut.memory);
  const domTouchEl = domTouchRoot ?? document.createElement('div');
  if (!domTouchRoot && canvas.parentElement) {
    domTouchEl.id = 'dom-touch-root';
    domTouchEl.className = 'dom-touch-root';
    domTouchEl.hidden = true;
    canvas.parentElement.appendChild(domTouchEl);
  }
  const domTouchView = new DomTouchView(domTouchEl, {
    fontSizeCss: DEFAULT_FONT_SIZE_CSS,
    lineHeight: DEFAULT_LINE_HEIGHT,
    onMutate: () => {
      if (!editor.is_read_only()) {
        void drainWalOps(false);
      }
      updateToolbar();
    },
    onSaveShortcut: () => {
      void saveActiveDocument();
    },
  });
  const walClient = new WalClient();
  let rafScheduled = false;
  let recoveryActive = false;
  let recoveredUris: string[] = [];
  let watchingActive = false;
  let resolvedTargetUri: string | null = requestedFile ? toFileUri(requestedFile) : null;
  let pumpPromise: Promise<void> | null = null;

  const updateToolbar = (): void => {
    const uri = editor.active_uri() ?? 'mem://scratch';
    const dirty = editor.is_dirty();
    const readOnly = editor.is_read_only();
    if (fileUriEl) fileUriEl.textContent = uri;
    if (dirtyBadgeEl) dirtyBadgeEl.hidden = !dirty;
    if (readonlyBadgeEl) readonlyBadgeEl.hidden = !readOnly;
    if (readonlyBannerEl) readonlyBannerEl.hidden = !readOnly;
    if (recoveryBannerEl) recoveryBannerEl.hidden = !recoveryActive;
    if (viewToggleBtn) {
      viewToggleBtn.textContent = activeViewKind === 'dom-touch' ? 'Desktop' : 'Touch';
    }
    if (saveBtn) {
      const canSave = !readOnly && uri.startsWith('file://') && client.isConnected() && dirty;
      saveBtn.disabled = !canSave;
    }
  };

  const renderOverlay = (): void => {
    if (!lspOverlayEl) return;
    const raw = editor.active_overlay_json();
    if (!raw) {
      lspOverlayEl.hidden = true;
      lspOverlayEl.replaceChildren();
      return;
    }
    const spec = JSON.parse(raw) as OverlaySpecDto;
    lspOverlayEl.hidden = false;
    lspOverlayEl.replaceChildren();

    const titleEl = document.createElement('div');
    titleEl.className = 'lsp-overlay-title';
    titleEl.textContent = spec.title;
    lspOverlayEl.appendChild(titleEl);

    if (spec.kind === 'popup') {
      const bodyEl = document.createElement('div');
      bodyEl.className = 'lsp-overlay-body';
      bodyEl.textContent = spec.input;
      lspOverlayEl.appendChild(bodyEl);
      return;
    }

    const listEl = document.createElement('ul');
    listEl.className = 'lsp-overlay-list';
    spec.items.forEach((item, idx) => {
      const li = document.createElement('li');
      li.className = idx === spec.selected_index ? 'lsp-overlay-item is-selected' : 'lsp-overlay-item';
      const labelSpan = document.createElement('span');
      labelSpan.textContent = item.label;
      li.appendChild(labelSpan);
      if (item.detail) {
        const detailSpan = document.createElement('span');
        detailSpan.className = 'lsp-overlay-detail';
        detailSpan.textContent = item.detail;
        li.appendChild(detailSpan);
      }
      li.addEventListener('click', () => {
        editor.apply_edit_intent(
          JSON.stringify({ Command: { name: 'lsp.completion_select', args: [String(idx)] } }),
        );
        editor.apply_edit_intent(
          JSON.stringify({ Command: { name: 'lsp.completion_accept', args: [] } }),
        );
        void pumpOutboundRequests();
        renderOverlay();
        scheduleRender();
        canvas.focus();
      });
      listEl.appendChild(li);
    });
    lspOverlayEl.appendChild(listEl);
  };

  const renderNow = (): void => {
    rafScheduled = false;
    if (activeViewKind === 'dom-touch') {
      domTouchView.render(editor);
    } else {
      view.render(editor);
    }
    updateToolbar();
    renderOverlay();
  };

  const scheduleRender = (): void => {
    if (rafScheduled) return;
    rafScheduled = true;
    requestAnimationFrame(renderNow);
  };

  const syncLayout = (): void => {
    if (activeViewKind === 'dom-touch') {
      domTouchView.syncLayout(editor, false);
      updateToolbar();
      return;
    }
    view.measureAndResizeCanvas(editor, DEFAULT_FONT_SIZE_CSS, DEFAULT_LINE_HEIGHT);
    renderNow();
  };

  const setActiveViewKind = (kind: 'webgl2' | 'dom-touch'): void => {
    activeViewKind = kind;
    if (kind === 'dom-touch') {
      canvas.hidden = true;
      domTouchView.attach(editor);
    } else {
      domTouchView.detach();
      canvas.hidden = false;
      view.measureAndResizeCanvas(editor, DEFAULT_FONT_SIZE_CSS, DEFAULT_LINE_HEIGHT);
      view.render(editor);
    }
    updateToolbar();
  };

  const getConflictSnapshot = (): ConflictSnapshot =>
    JSON.parse(editor.conflict_snapshot_json()) as ConflictSnapshot;

  const syncConflictUi = (): void => {
    conflictModal.render(getConflictSnapshot(), editor.active_uri() ?? null);
    updateToolbar();
  };

  const runConflictCommand = async (command: string, args: string[] = []): Promise<void> => {
    conflictModal.setBusy(true);
    try {
      const changed = editor.dispatch_conflict_command(
        command,
        args.length > 0 ? JSON.stringify(args) : undefined,
      );
      if (changed) {
        await drainWalOps(true);
        syncLayout();
      }
      syncConflictUi();
      await pumpOutboundRequests();
    } finally {
      conflictModal.setBusy(false);
      syncConflictUi();
    }
  };

  const conflictModal = new ConflictModalController({
    appRoot,
    returnFocusEl: canvas,
    callbacks: {
      onDiff: (uri) => {
        void runConflictCommand('conflict.diff', [uri]);
      },
      onKeepLocal: (uri) => {
        if (editor.is_read_only()) return;
        void runConflictCommand('conflict.keep_local', [uri]);
      },
      onAdoptRemote: (uri) => {
        if (editor.is_read_only()) return;
        void runConflictCommand('conflict.adopt_remote', [uri]);
      },
      onSaveAs: (sourceUri, destination) => {
        if (editor.is_read_only()) return;
        void runConflictCommand('conflict.save_as', [sourceUri, destination]);
      },
      onDismissConflict: () => {
        void runConflictCommand('conflict.dismiss');
      },
      onDismissExternal: (uri) => {
        void runConflictCommand('conflict.dismiss_external', [uri]);
      },
      onDismissNotice: (id) => {
        void runConflictCommand('conflict.dismiss_notice', [String(id)]);
      },
      onOpenSaveAsForExternal: (uri) => {
        void runConflictCommand('conflict.diff', [uri]).then(() => {
          conflictModal.focusSaveAs();
        });
      },
    },
  });

  const drainWalOps = (awaitWrites: boolean, allowWhenReadOnly = false): Promise<void> => {
    if (editor.is_read_only() && !allowWhenReadOnly) {
      while (editor.pop_wal_op_json()) {
        editor.take_wal_frame_bytes();
      }
      return Promise.resolve();
    }

    const ops: Array<Promise<void>> = [];
    while (true) {
      const metaJson = editor.pop_wal_op_json();
      if (!metaJson) break;
      const meta = JSON.parse(metaJson) as WalOpMeta;
      if (meta.kind === 'snapshot') {
        const frame = editor.take_wal_frame_bytes();
        ops.push(walClient.writeSnapshot(meta.uri, frame));
      } else if (meta.kind === 'tx') {
        const frame = editor.take_wal_frame_bytes();
        ops.push(walClient.appendTx(meta.uri, frame));
      } else if (meta.kind === 'clear') {
        ops.push(walClient.clearBuffer(meta.uri));
      }
    }
    if (ops.length === 0) {
      return Promise.resolve();
    }
    const batch = Promise.all(ops).then(() => walClient.flush());
    if (!awaitWrites) {
      return batch.catch((err) => {
        if (wsStatusEl) {
          wsStatusEl.textContent = err instanceof Error ? `wal error: ${err.message}` : 'wal error';
          wsStatusEl.classList.add('is-error');
        }
      });
    }
    return batch;
  };

  const showRecoveryBanner = (report: WalReplayReport): void => {
    if (report.restored_uris.length === 0) {
      recoveryActive = false;
      recoveredUris = [];
      return;
    }
    recoveryActive = true;
    recoveredUris = [...report.restored_uris];
    if (recoveryBannerTextEl) {
      const target = report.active_uri ?? report.restored_uris[0];
      recoveryBannerTextEl.textContent = `Recovered unsaved edits from local WAL (${target}).`;
    }
  };

  const pumpOutboundRequests = (): Promise<void> => {
    if (pumpPromise) {
      return pumpPromise;
    }
    const run = async (): Promise<void> => {
      while (client.isConnected()) {
        const reqs = JSON.parse(editor.take_outbound_requests_json()) as SystemRequestEnvelope[];
        if (reqs.length === 0) break;
        for (const req of reqs) {
          if (!client.isConnected()) break;
          if (req.method === 'lsp_stream_chunk') {
            client.sendRawEnvelope(req);
            continue;
          }
          const resp = await client.sendEnvelope(req);
          const changed = editor.handle_system_response_json(JSON.stringify(resp));
          await drainWalOps(true);
          if (changed) {
            syncLayout();
          }
          renderOverlay();
          syncConflictUi();
        }
      }
    };
    pumpPromise = run().finally(() => {
      pumpPromise = null;
    });
    return pumpPromise;
  };

  const handleIncomingEnvelope = async (envelope: SystemResponseEnvelope): Promise<void> => {
    const changed = editor.handle_system_response_json(JSON.stringify(envelope));
    await drainWalOps(true);
    if (changed) {
      syncLayout();
    }
    renderOverlay();
    syncConflictUi();
    await pumpOutboundRequests();
  };

  const wsProto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const wsUrl = `${wsProto}//${window.location.host}/ws`;
  const client = new SystemClient({
    url: wsUrl,
    onStatusChange: (connected, err) => {
      if (!connected) {
        watchingActive = false;
      }
      if (wsStatusEl) {
        wsStatusEl.textContent = connected ? 'connected' : err ? 'error' : 'disconnected';
        wsStatusEl.classList.toggle('is-connected', connected);
        wsStatusEl.classList.toggle('is-error', Boolean(err));
      }
      updateToolbar();
    },
    onWatchEvent: (envelope) => {
      void handleIncomingEnvelope(envelope);
    },
    onSystemResponse: (envelope) => {
      void handleIncomingEnvelope(envelope);
    },
  });

  const sessionLock = new SessionLockManager(sessionId, {
    onOwnershipChange: (isOwner) => {
      editor.set_read_only(!isOwner);
      updateToolbar();
      scheduleRender();
    },
    onBeforeRelease: async () => {
      await drainWalOps(true, true);
      await walClient.flush();
      await walClient.setReadOnly(true);
    },
    onSyncWalRequest: async () => {
      await drainWalOps(true, true);
      await walClient.flush();
      const bytes = await walClient.loadSession();
      return bytes.byteLength > 0 ? bytes : null;
    },
  });

  const resolveDefaultTargetUri = async (): Promise<string | null> => {
    if (resolvedTargetUri) return resolvedTargetUri;
    if (!client.isConnected()) return null;
    const healthResp = await fetch('/health');
    if (!healthResp.ok) return null;
    const health = (await healthResp.json()) as HealthPayload;
    const rootUri = toFileUri(health.workspace_root);
    const listed = await client.list(rootUri, false);
    const firstFile = listed.entries.find((e) => !e.is_dir);
    if (firstFile) {
      resolvedTargetUri = firstFile.uri;
      return resolvedTargetUri;
    }
    return null;
  };

  const performTakeOver = async (): Promise<boolean> => {
    if (takeoverBtn) takeoverBtn.disabled = true;
    try {
      const acquired = await sessionLock.takeOver();
      if (!acquired || !sessionLock.isOwner()) {
        return false;
      }

      editor.set_read_only(false);
      try {
        await walClient.setReadOnly(false);
        if (!sessionLock.isOwner()) {
          await walClient.setReadOnly(true);
          return false;
        }
        const walBytes = await walClient.loadSession();
        if (!sessionLock.isOwner()) {
          return false;
        }
        if (walBytes.byteLength > 0) {
          const report = JSON.parse(editor.replay_wal_bytes(walBytes)) as WalReplayReport;
          showRecoveryBanner(report);
        } else {
          const uri = editor.active_uri() ?? resolvedTargetUri;
          if (uri && uri.startsWith('file://') && client.isConnected()) {
            const doc = await client.read(uri);
            const lang = inferLanguageId(doc.uri) ?? undefined;
            editor.reload_document(
              doc.uri,
              doc.content,
              JSON.stringify(doc.base_revision),
              lang,
            );
            await drainWalOps(true);
          }
          recoveryActive = false;
          recoveredUris = [];
        }
      } finally {
        editor.set_read_only(!sessionLock.isOwner());
        syncLayout();
      }
      canvas.hidden = activeViewKind === 'dom-touch';
      if (activeViewKind === 'dom-touch') {
        domTouchView.focus();
      } else {
        canvas.focus();
      }
      return true;
    } finally {
      if (takeoverBtn) takeoverBtn.disabled = false;
    }
  };

  const discardRecovery = async (): Promise<void> => {
    if (editor.is_read_only()) return;
    const activeUri = editor.active_uri();
    const candidates = recoveredUris.length > 0 ? [...recoveredUris] : activeUri ? [activeUri] : [];
    if (candidates.length === 0) return;

    const ordered = activeUri && candidates.includes(activeUri)
      ? [...candidates.filter((u) => u !== activeUri), activeUri]
      : candidates;

    for (const uri of ordered) {
      await walClient.clearBuffer(uri);
      if (uri.startsWith('file://') && client.isConnected()) {
        try {
          const doc = await client.read(uri);
          const lang = inferLanguageId(doc.uri) ?? undefined;
          editor.reload_document(doc.uri, doc.content, JSON.stringify(doc.base_revision), lang);
        } catch {
          editor.reload_document(uri, '', undefined, inferLanguageId(uri) ?? undefined);
        }
      } else {
        editor.reload_document(uri, '', undefined, inferLanguageId(uri) ?? undefined);
      }
    }
    await walClient.flush();
    await drainWalOps(true);
    recoveryActive = false;
    recoveredUris = [];
    syncLayout();
  };

  const saveActiveDocument = async (): Promise<boolean> => {
    if (editor.is_read_only()) {
      return false;
    }
    const uri = editor.active_uri();
    if (!uri || !uri.startsWith('file://') || !client.isConnected()) {
      return false;
    }
    const baseRevRaw = editor.base_revision_json();
    const expectedBase = baseRevRaw ? (JSON.parse(baseRevRaw) as BaseRevision) : null;
    const resp = await client.request('write_cas', {
      uri,
      expected_base: expectedBase,
      content: editor.active_text(),
    });
    await handleIncomingEnvelope(resp);
    if (resp.kind === 'write_cas_ok') {
      recoveredUris = recoveredUris.filter((u) => u !== uri);
      recoveryActive = recoveredUris.length > 0;
      syncConflictUi();
      return true;
    }
    if (resp.kind === 'write_cas_conflict' && wsStatusEl) {
      wsStatusEl.textContent = `conflict: ${resp.result.message}`;
      wsStatusEl.classList.add('is-error');
    }
    return false;
  };

  const openFile = async (pathOrUri: string): Promise<boolean> => {
    if (!client.isConnected()) {
      return false;
    }
    const uri = toFileUri(pathOrUri);
    const lang = inferLanguageId(uri);
    const args = lang ? [uri, lang] : [uri];
    const beforeNoticeCount = getConflictSnapshot().notices.length;
    const beforeLastId = getConflictSnapshot().notices.at(-1)?.id ?? 0;
    await runConflictCommand('conflict.open_file', args);
    const afterNotices = getConflictSnapshot().notices;
    const addedError =
      afterNotices.length > beforeNoticeCount ||
      (afterNotices.at(-1)?.id ?? 0) > beforeLastId;
    return !addedError;
  };

  // Acquire navigator.locks single-owner lock before touching WAL
  const isOwner = await sessionLock.acquireInitial();
  editor.set_read_only(!isOwner);
  await walClient.init(sessionId, !isOwner, preferredBackend);

  // Initial scratch buffer so canvas is immediately usable
  editor.open_document('mem://scratch', '', undefined, undefined);

  // Restore WAL before connecting to daemon
  let initialWalBytes = await walClient.loadSession();
  if (initialWalBytes.byteLength === 0 && !isOwner) {
    const synced = await sessionLock.requestWalSnapshotFromOwner();
    if (synced && synced.byteLength > 0) {
      initialWalBytes = synced;
    }
  }
  if (initialWalBytes.byteLength > 0) {
    const report = JSON.parse(editor.replay_wal_bytes(initialWalBytes)) as WalReplayReport;
    showRecoveryBanner(report);
  }
  domTouchView.applyThemeVars(editor);
  setActiveViewKind(activeViewKind);

  // Expose synchronous inspection & test hooks before async WS connect
  window.__slimvim = {
    isReady: () => true,
    isConnected: () => client.isConnected(),
    isWatching: () => watchingActive,
    activeUri: () => editor.active_uri() ?? null,
    isDirty: () => editor.is_dirty(),
    isReadOnly: () => editor.is_read_only(),
    walBackend: () => walClient.getBackendKind(),
    baseRevisionJson: () => editor.base_revision_json() ?? null,
    activeText: () => editor.active_text(),
    conflictSnapshot: getConflictSnapshot,
    openFile,
    cursorByte: () => editor.cursor_byte() ?? null,
    cols: () => editor.cols(),
    rows: () => editor.rows(),
    cellWidth: () => editor.cell_width(),
    cellHeight: () => editor.cell_height(),
    bgCount: () => editor.bg_count(),
    glyphCount: () => editor.glyph_count(),
    primitiveCount: () => editor.primitive_count(),
    overlayCount: () => editor.overlay_count(),
    getRowText: (row: number) => editor.get_row_text(row),
    cursorRow: () => editor.cursor_row() ?? null,
    cursorCol: () => editor.cursor_col() ?? null,
    viewKind: () => activeViewKind,
    setViewKind: (kind: 'webgl2' | 'dom-touch') => {
      setActiveViewKind(kind);
    },
    setThemeJson: (themeJson: string) => {
      editor.set_theme_json(themeJson);
      domTouchView.applyThemeVars(editor);
      renderNow();
    },
    domTouchSnapshot: () =>
      activeViewKind === 'dom-touch'
        ? (JSON.parse(editor.dom_touch_snapshot_json()) as DomTouchSnapshot | null)
        : null,
    undoNodeCount: () => editor.undo_node_count(),
    fontUrlsFetched: () => [...fetchedFontUrls],
    decorations: () => JSON.parse(editor.decorations_json()) as DecorationDto[],
    activeOverlay: () => {
      const raw = editor.active_overlay_json();
      return raw ? (JSON.parse(raw) as OverlaySpecDto) : null;
    },
    statusMessage: () => editor.status_message() ?? null,
    dispatchCommand: (name: string, args: string[] = []) => {
      const changed = editor.apply_edit_intent(
        JSON.stringify({ Command: { name, args } }),
      );
      void pumpOutboundRequests();
      renderOverlay();
      if (changed) {
        if (!editor.is_read_only()) {
          void drainWalOps(false);
        }
        scheduleRender();
      }
      return changed;
    },
    save: saveActiveDocument,
    flushWal: async () => {
      await drainWalOps(true);
      await walClient.flush();
    },
    takeOver: performTakeOver,
    discardRecovery,
    triggerMemoryGrow: (pages: number) => {
      const prevBytes = wasmOut.memory.buffer.byteLength;
      wasmOut.memory.grow(pages);
      const nextBytes = wasmOut.memory.buffer.byteLength;
      return { prevBytes, nextBytes };
    },
    forceRender: () => {
      editor.rebuild_frame();
      renderNow();
    },
  };

  saveBtn?.addEventListener('click', () => {
    void saveActiveDocument();
  });
  viewToggleBtn?.addEventListener('click', () => {
    setActiveViewKind(activeViewKind === 'dom-touch' ? 'webgl2' : 'dom-touch');
  });
  takeoverBtn?.addEventListener('click', () => {
    void performTakeOver();
  });
  discardWalBtn?.addEventListener('click', () => {
    void discardRecovery();
  });
  dismissRecoveryBtn?.addEventListener('click', () => {
    recoveryActive = false;
    recoveredUris = [];
    updateToolbar();
  });

  canvas.addEventListener('keydown', (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && ev.key.toLowerCase() === 's') {
      ev.preventDefault();
      void saveActiveDocument();
      return;
    }
    const intent = encodeKeyboardEventToIntent(ev);
    if (!intent) return;
    ev.preventDefault();
    const changed = editor.apply_edit_intent(JSON.stringify(intent));
    void pumpOutboundRequests();
    renderOverlay();
    if (changed) {
      if (!editor.is_read_only()) {
        void drainWalOps(false);
      }
      scheduleRender();
    }
  });

  const resizeObserver = new ResizeObserver(() => {
    syncLayout();
  });
  resizeObserver.observe(canvas);
  resizeObserver.observe(domTouchEl);
  window.addEventListener('resize', syncLayout);
  window.addEventListener('pagehide', (ev) => {
    if (!ev.persisted) {
      void sessionLock.dispose();
    }
  });

  if (!offline) {
    try {
      await client.connect();
      const cfgResp = await client.request('get_config');
      if (cfgResp.kind === 'config') {
        await handleIncomingEnvelope({ ...cfgResp, id: null });
        domTouchView.applyThemeVars(editor);
      }
      const healthResp = await fetch('/health');
      if (healthResp.ok) {
        const health = (await healthResp.json()) as HealthPayload;
        const rootUri = toFileUri(health.workspace_root);
        await client.watch(rootUri, true);
        watchingActive = true;
      }
      if (!recoveryActive) {
        const targetUri = await resolveDefaultTargetUri();
        if (targetUri) {
          const alreadyRestoredDirty =
            editor.has_open_buffer(targetUri) && editor.is_buffer_dirty(targetUri);
          if (!alreadyRestoredDirty) {
            await openFile(targetUri);
          }
        }
      }
      await pumpOutboundRequests();
    } catch (err) {
      if (wsStatusEl) {
        wsStatusEl.textContent = err instanceof Error ? err.message : 'connection failed';
        wsStatusEl.classList.add('is-error');
      }
    }
  }
}

if (typeof document !== 'undefined') {
  void bootstrap();
}
