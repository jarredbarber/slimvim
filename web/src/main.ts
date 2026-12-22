import initWasm, { SlimVimEditor } from './wasm-pkg/slimvim_wasm';
import { KeyboardController } from './input/keyEncode';
import { CanvasMetricsCache, MouseController } from './input/mouse';
import {
  SystemClient,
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
import {
  TouchOverlayController,
  type OverlayItemDto,
  type OverlaySpecDto,
} from './ui/touchOverlay';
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
const UI_PREFS_STORAGE_KEY = 'slimvim.ui_prefs.v1';
const PRIMARY_FONT_URL = '/fonts/JetBrainsMono-Regular.ttf';
const BOLD_FONT_URL = '/fonts/JetBrainsMono-Bold.ttf';
const ITALIC_FONT_URL = '/fonts/JetBrainsMono-Italic.ttf';
const FALLBACK_FONT_URL = '/fonts/SymbolsNerdFontMono-Regular.ttf';
const CHORD_TIMEOUT_MS = 500;

interface HealthPayload {
  status: string;
  workspace_root: string;
}

export type { OverlayItemDto, OverlaySpecDto };

export interface DecorationDto {
  id: number;
  namespace: string;
  kind: unknown;
  start_byte: number;
  end_byte: number;
  label: string | null;
  style_token: string | null;
}

export interface UiSettingsDto {
  theme: string;
  font_size: number;
  line_height: number;
  floating_opacity: number;
  backdrop_blur: boolean;
  soft_wrap: boolean;
  scrolloff: number;
  relativenumber: boolean;
}

export interface SlimVimDebugHandle {
  isReady: () => boolean;
  isConnected: () => boolean;
  isWatching: () => boolean;
  activeUri: () => string | null;
  activeDisplayPath: () => string | null;
  activeMode: () => string;
  activeViewId: () => number | null;
  viewCount: () => number;
  viewScrollLine: (viewId: number) => number | null;
  viewCursorByte: (viewId: number) => number | null;
  layerCount: () => number;
  layerHasBlend: (idx: number) => boolean;
  setFloatingOpacity: (opacity: number) => void;
  setBackdropBlur: (enabled: boolean) => void;
  statusLineText: () => string;
  statusMessage: () => string | null;
  overlayJson: () => string | null;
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
  gutterCols: () => number;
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
  uiSettings: () => UiSettingsDto;
  domTouchSnapshot: () => DomTouchSnapshot | null;
  undoNodeCount: () => number;
  fontUrlsFetched: () => string[];
  decorations: () => DecorationDto[];
  activeOverlay: () => OverlaySpecDto | null;
  dispatchCommand: (name: string, args?: string[]) => boolean;
  setDecorationsJson: (uri: string, decorationsJson: string) => void;
  hitTestJson: (xPx: number, yPx: number) => string | null;
  sampleVisibleGlyphColors: () => string[];
  save: () => Promise<boolean>;
  flushWal: () => Promise<void>;
  takeOver: () => Promise<boolean>;
  discardRecovery: () => Promise<void>;
  triggerMemoryGrow: (pages: number) => { prevBytes: number; nextBytes: number };
  lastKeyCommitMs: () => number;
  applyEditIntent: (intentJson: string) => { changed: boolean; commitMs: number };
  prepareRenderFrame: () => {
    prepareMs: number;
    bgFloats: number;
    glyphFloats: number;
    primitiveFloats: number;
    overlayFloats: number;
  };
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
  const filesBtn = document.getElementById('files-btn') as HTMLButtonElement | null;
  const fileUriEl = document.getElementById('file-uri');
  const dirtyBadgeEl = document.getElementById('dirty-badge');
  const readonlyBadgeEl = document.getElementById('readonly-badge');
  const wsStatusEl = document.getElementById('ws-status');
  const settingsBtn = document.getElementById('settings-btn') as HTMLButtonElement | null;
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
  const [wasmOut, primaryFont, boldFont, italicFont, fallbackFont] = await Promise.all([
    initWasm(),
    fetchFontBytes(PRIMARY_FONT_URL, true).then((b) => {
      if (b) fetchedFontUrls.push(PRIMARY_FONT_URL);
      return b;
    }),
    fetchFontBytes(BOLD_FONT_URL, false).then((b) => {
      if (b) fetchedFontUrls.push(BOLD_FONT_URL);
      return b;
    }),
    fetchFontBytes(ITALIC_FONT_URL, false).then((b) => {
      if (b) fetchedFontUrls.push(ITALIC_FONT_URL);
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
  if (boldFont || italicFont) {
    editor.set_styled_fonts(boldFont ?? undefined, italicFont ?? undefined);
  }

  const view = new WebGL2View(canvas, wasmOut.memory);
  const metricsCache = new CanvasMetricsCache(canvas);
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
  let idleSyntaxScheduled = false;
  let timeoutTimerId: number | null = null;
  let recoveryActive = false;
  let recoveredUris: string[] = [];
  let watchingActive = false;
  let resolvedTargetUri: string | null = requestedFile ? toFileUri(requestedFile) : null;
  let pumpPromise: Promise<void> | null = null;
  let pumpPending = false;
  let lastKeyCommitMs = 0;
  let currentUiSettings: UiSettingsDto = JSON.parse(editor.ui_settings_json()) as UiSettingsDto;

  const applyUiSettingsToViews = (persistLocal: boolean): void => {
    const next = JSON.parse(editor.ui_settings_json()) as UiSettingsDto;
    const metricsChanged =
      next.font_size !== currentUiSettings.font_size ||
      next.line_height !== currentUiSettings.line_height;
    const themeChanged = next.theme !== currentUiSettings.theme;
    currentUiSettings = next;

    view.setFloatingOpacity(next.floating_opacity);
    view.setBackdropBlur(next.backdrop_blur);
    if (lspOverlayEl) {
      lspOverlayEl.style.opacity = String(next.floating_opacity);
      lspOverlayEl.style.backdropFilter = next.backdrop_blur ? 'blur(10px)' : 'none';
    }
    if (themeChanged) {
      domTouchView.applyThemeVars(editor);
    }
    domTouchView.setTypography(next.font_size, next.line_height);
    if (metricsChanged && activeViewKind === 'webgl2') {
      view.measureAndResizeCanvas(editor, next.font_size, next.line_height);
      metricsCache.refresh();
    }
    if (persistLocal) {
      try {
        window.localStorage.setItem(UI_PREFS_STORAGE_KEY, JSON.stringify(next));
      } catch {
        // Ignore storage errors
      }
    }
  };

  const updateToolbar = (): void => {
    const uri = editor.active_uri() ?? 'mem://scratch';
    const displayPath = editor.active_display_path() ?? uri;
    const dirty = editor.is_dirty();
    const readOnly = editor.is_read_only();
    if (fileUriEl) {
      fileUriEl.textContent = displayPath;
      fileUriEl.title = uri;
    }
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
    conflictModal.setReadOnly(readOnly);
  };

  const touchOverlay = lspOverlayEl
    ? new TouchOverlayController(lspOverlayEl, {
        onCommand: (name, args = []) => {
          editor.apply_edit_intent(JSON.stringify({ Command: { name, args } }));
          flushPostDispatch();
          scheduleRender();
        },
        onCommands: (commands) => {
          for (const [name, args = []] of commands) {
            editor.apply_edit_intent(JSON.stringify({ Command: { name, args } }));
          }
          flushPostDispatch();
          scheduleRender();
        },
        onKeyChord: (key) => {
          const keyCode =
            key === 'Enter' ? 'Enter' : key === 'Escape' ? 'Escape' : { Char: key };
          editor.apply_key_chord(
            JSON.stringify({
              KeyChord: {
                key: keyCode,
                modifiers: { ctrl: false, alt: false, shift: false, meta: false },
              },
            }),
            performance.now(),
          );
          flushPostDispatch();
          scheduleRender();
        },
        onClose: () => {
          focusActiveView();
        },
      })
    : null;

  const renderOverlay = (): void => {
    if (!lspOverlayEl) return;
    const raw = editor.active_overlay_json();
    if (!raw) {
      touchOverlay?.render(null, editor.is_read_only());
      return;
    }
    const spec = JSON.parse(raw) as OverlaySpecDto;
    const isLspOverlay = spec.id.startsWith('lsp.') || spec.id.startsWith('lsp_client.');

    if (activeViewKind === 'webgl2') {
      if (!isLspOverlay) {
        touchOverlay?.render(null, editor.is_read_only());
        return;
      }
    } else if (!isLspOverlay) {
      touchOverlay?.render(spec, editor.is_read_only());
      return;
    }

    touchOverlay?.clearState();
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
        focusActiveView();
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

  const scheduleIdleSyntax = (): void => {
    if (idleSyntaxScheduled) return;
    idleSyntaxScheduled = true;
    const step = (): void => {
      idleSyntaxScheduled = false;
      const progressed = editor.tick_idle_syntax(64);
      if (progressed) {
        scheduleRender();
        scheduleIdleSyntax();
      }
    };
    const ric = (window as unknown as { requestIdleCallback?: (cb: () => void) => number })
      .requestIdleCallback;
    if (typeof ric === 'function') {
      ric(step);
    } else {
      window.setTimeout(step, 16);
    }
  };

  const scheduleTimeoutTick = (): void => {
    if (timeoutTimerId !== null) {
      window.clearTimeout(timeoutTimerId);
    }
    const overlayRaw = editor.active_overlay_json();
    const isWhichKey = overlayRaw ? (JSON.parse(overlayRaw) as OverlaySpecDto).id === 'which_key.overlay' : false;
    const delayMs = isWhichKey ? 5016 : CHORD_TIMEOUT_MS + 16;
    timeoutTimerId = window.setTimeout(() => {
      timeoutTimerId = null;
      if (editor.tick_timeouts(performance.now())) {
        flushPostDispatch();
        scheduleRender();
      }
    }, delayMs);
  };

  const focusActiveView = (): void => {
    if (activeViewKind === 'dom-touch') {
      domTouchView.focus();
    } else {
      canvas.focus();
    }
  };

  const syncLayout = (): void => {
    if (activeViewKind === 'dom-touch') {
      domTouchView.syncLayout(editor, false);
      updateToolbar();
      renderOverlay();
      return;
    }
    view.measureAndResizeCanvas(editor, currentUiSettings.font_size, currentUiSettings.line_height);
    metricsCache.refresh();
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
      view.measureAndResizeCanvas(editor, currentUiSettings.font_size, currentUiSettings.line_height);
      metricsCache.refresh();
      view.render(editor);
    }
    updateToolbar();
    renderOverlay();
  };

  const getConflictSnapshot = (): ConflictSnapshot =>
    JSON.parse(editor.conflict_snapshot_json()) as ConflictSnapshot;

  const syncConflictUi = (): void => {
    conflictModal.render(getConflictSnapshot(), editor.active_uri() ?? null, editor.is_read_only());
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
    returnFocusEl: () => (activeViewKind === 'dom-touch' ? domTouchView : canvas),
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
    },
  });

  const clearRecoveredUris = (uris: string[]): void => {
    if (uris.length === 0 || recoveredUris.length === 0) return;
    const clearedSet = new Set(uris);
    const remaining = recoveredUris.filter((u) => !clearedSet.has(u));
    if (remaining.length === recoveredUris.length) return;
    recoveredUris = remaining;
    recoveryActive = recoveredUris.length > 0;
    if (recoveryActive && recoveryBannerTextEl) {
      const active = editor.active_uri();
      const target = active && recoveredUris.includes(active) ? active : recoveredUris[0];
      recoveryBannerTextEl.textContent = `Recovered unsaved edits from local WAL (${target}).`;
    }
  };

  const drainWalOps = (awaitWrites: boolean, allowWhenReadOnly = false): Promise<void> => {
    if (editor.is_read_only() && !allowWhenReadOnly) {
      while (editor.pop_wal_op_json()) {
        editor.take_wal_frame_bytes();
      }
      return Promise.resolve();
    }

    const ops: Array<Promise<void>> = [];
    const clearedUris: string[] = [];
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
        clearedUris.push(meta.uri);
        ops.push(walClient.clearBuffer(meta.uri));
      }
    }
    if (ops.length === 0) {
      return Promise.resolve();
    }
    const batch = Promise.all(ops)
      .then(() => walClient.flush())
      .then(() => {
        if (clearedUris.length > 0) {
          clearRecoveredUris(clearedUris);
          updateToolbar();
        }
      });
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

  const flushPostDispatch = (): void => {
    const clipWrite = editor.take_pending_clipboard_write();
    if (clipWrite !== undefined) {
      void navigator.clipboard?.writeText?.(clipWrite).catch(() => {});
    }
    const hostCmdsRaw = editor.take_host_commands_json();
    const hostCmds = JSON.parse(hostCmdsRaw) as Array<[string, string[]]>;
    for (const [cmdId] of hostCmds) {
      if (cmdId === 'view.toggle_touch') {
        setActiveViewKind(activeViewKind === 'dom-touch' ? 'webgl2' : 'dom-touch');
      }
    }
    if (!editor.is_read_only()) {
      void drainWalOps(false);
    }
    applyUiSettingsToViews(true);
    void pumpOutboundRequests();
    renderOverlay();
    scheduleIdleSyntax();
    updateToolbar();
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

  const lastSaveOutcome = new Map<string, boolean>();

  const applySystemResponse = async (
    resp: SystemResponseEnvelope,
    requestMethod?: string,
    requestUri?: string | null,
    persistConfig = true,
  ): Promise<void> => {
    const beforeNoticeId = getConflictSnapshot().notices.at(-1)?.id ?? 0;
    const changed = editor.handle_system_response_json(JSON.stringify(resp));
    if (resp.kind === 'config') {
      domTouchView.applyThemeVars(editor);
      applyUiSettingsToViews(persistConfig);
    } else if (changed) {
      applyUiSettingsToViews(false);
    }
    if (requestMethod === 'write_cas') {
      if (resp.kind === 'write_cas_ok') {
        if (requestUri) {
          lastSaveOutcome.set(requestUri, true);
        }
        if (wsStatusEl && client.isConnected()) {
          wsStatusEl.textContent = 'connected';
          wsStatusEl.classList.remove('is-error');
          wsStatusEl.classList.add('is-connected');
        }
      } else if (resp.kind === 'write_cas_conflict') {
        if (requestUri) {
          lastSaveOutcome.set(requestUri, false);
        }
        if (wsStatusEl) {
          wsStatusEl.textContent = `conflict: ${resp.result.message}`;
          wsStatusEl.classList.add('is-error');
        }
      } else if (resp.kind === 'error') {
        if (requestUri) {
          lastSaveOutcome.set(requestUri, false);
        }
        if (wsStatusEl) {
          wsStatusEl.textContent = `save error: ${resp.result.message}`;
          wsStatusEl.classList.add('is-error');
        }
        const afterNoticeId = getConflictSnapshot().notices.at(-1)?.id ?? 0;
        if (afterNoticeId === beforeNoticeId) {
          editor.dispatch_conflict_command(
            'conflict.report_error',
            JSON.stringify([resp.result.code, resp.result.message, requestUri ?? '']),
          );
        }
      }
    }
    await drainWalOps(true);
    if (changed) {
      syncLayout();
      scheduleIdleSyntax();
    }
    renderOverlay();
    syncConflictUi();
  };

  const pumpOutboundRequests = (): Promise<void> => {
    if (pumpPromise) {
      pumpPending = true;
      return pumpPromise;
    }
    const run = async (): Promise<void> => {
      while (client.isConnected()) {
        pumpPending = false;
        const reqs = JSON.parse(editor.take_outbound_requests_json()) as SystemRequestEnvelope[];
        if (reqs.length === 0) {
          if (!pumpPending) break;
          continue;
        }
        for (const req of reqs) {
          if (!client.isConnected()) break;
          let resp: SystemResponseEnvelope;
          try {
            resp = await client.sendEnvelope(req);
          } catch (err) {
            resp = {
              jsonrpc: '2.0',
              id: req.id,
              kind: 'error',
              result: {
                code: 'io_error',
                message: err instanceof Error ? err.message : 'request failed',
                retryable: true,
              },
            };
          }
          const reqUri = typeof req.params.uri === 'string' ? req.params.uri : null;
          await applySystemResponse(resp, req.method, reqUri);
        }
      }
    };
    pumpPromise = run().finally(() => {
      pumpPromise = null;
      if (pumpPending) {
        pumpPending = false;
        void pumpOutboundRequests();
      }
    });
    return pumpPromise;
  };

  const handleIncomingEnvelope = async (envelope: SystemResponseEnvelope): Promise<void> => {
    await applySystemResponse(envelope);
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
      syncConflictUi();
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

  const resolveDefaultTargetUri = async (rootUri: string | null): Promise<string | null> => {
    if (resolvedTargetUri) return resolvedTargetUri;
    if (!client.isConnected() || !rootUri) return null;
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
            editor.reload_document(
              doc.uri,
              doc.content,
              JSON.stringify(doc.base_revision),
              undefined,
            );
            await drainWalOps(true);
          }
          recoveryActive = false;
          recoveredUris = [];
        }
      } finally {
        editor.set_read_only(!sessionLock.isOwner());
        syncLayout();
        syncConflictUi();
      }
      canvas.hidden = activeViewKind === 'dom-touch';
      focusActiveView();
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
          editor.reload_document(doc.uri, doc.content, JSON.stringify(doc.base_revision), undefined);
        } catch {
          editor.reload_document(uri, '', undefined, undefined);
        }
      } else {
        editor.reload_document(uri, '', undefined, undefined);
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
    lastSaveOutcome.delete(uri);
    await runConflictCommand('conflict.save', [uri]);
    return lastSaveOutcome.get(uri) ?? false;
  };

  const openFile = async (pathOrUri: string): Promise<boolean> => {
    if (!client.isConnected()) {
      return false;
    }
    const uri = toFileUri(pathOrUri);
    const args = [uri];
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

  let storedLocalPrefsRaw: string | null = null;
  try {
    storedLocalPrefsRaw = window.localStorage.getItem(UI_PREFS_STORAGE_KEY);
    if (storedLocalPrefsRaw) {
      editor.apply_local_ui_prefs_json(storedLocalPrefsRaw);
    }
  } catch {
    storedLocalPrefsRaw = null;
  }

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
  applyUiSettingsToViews(false);
  setActiveViewKind(activeViewKind);

  // Expose synchronous inspection & test hooks before async WS connect
  window.__slimvim = {
    isReady: () => true,
    isConnected: () => client.isConnected(),
    isWatching: () => watchingActive,
    activeUri: () => editor.active_uri() ?? null,
    activeDisplayPath: () => editor.active_display_path() ?? null,
    activeMode: () => editor.active_mode(),
    activeViewId: () => {
      const id = editor.active_view_id();
      return id !== undefined ? Number(id) : null;
    },
    viewCount: () => editor.view_count(),
    viewScrollLine: (viewId: number) => editor.view_scroll_line(BigInt(viewId)) ?? null,
    viewCursorByte: (viewId: number) => editor.view_cursor_byte(BigInt(viewId)) ?? null,
    layerCount: () => editor.layer_count(),
    layerHasBlend: (idx: number) => editor.layer_has_blend(idx),
    setFloatingOpacity: (opacity: number) => {
      view.setFloatingOpacity(opacity);
      scheduleRender();
    },
    setBackdropBlur: (enabled: boolean) => {
      view.setBackdropBlur(enabled);
      scheduleRender();
    },
    statusLineText: () => editor.status_line_text(),
    statusMessage: () => editor.status_message() ?? null,
    overlayJson: () => editor.active_overlay_json() ?? null,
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
    gutterCols: () => editor.gutter_cols(),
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
      applyUiSettingsToViews(true);
      renderNow();
    },
    uiSettings: () => JSON.parse(editor.ui_settings_json()) as UiSettingsDto,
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
    dispatchCommand: (name: string, args: string[] = []) => {
      const changed = editor.apply_edit_intent(
        JSON.stringify({ Command: { name, args } }),
      );
      flushPostDispatch();
      if (changed) {
        scheduleRender();
      }
      return changed;
    },
    setDecorationsJson: (uri: string, decorationsJson: string) => {
      editor.set_decorations_json(uri, decorationsJson);
      renderNow();
    },
    hitTestJson: (xPx: number, yPx: number) => editor.hit_test_json(xPx, yPx) ?? null,
    sampleVisibleGlyphColors: () => {
      const len = editor.glyph_len();
      if (len === 0) return [];
      const data = new Float32Array(wasmOut.memory.buffer, editor.glyph_ptr(), len);
      const colors = new Set<string>();
      for (let i = 0; i < data.length; i += 12) {
        const r = Math.round(data[i + 8] * 255);
        const g = Math.round(data[i + 9] * 255);
        const b = Math.round(data[i + 10] * 255);
        colors.add(`#${r.toString(16).padStart(2, '0')}${g.toString(16).padStart(2, '0')}${b.toString(16).padStart(2, '0')}`);
      }
      return Array.from(colors);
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
    lastKeyCommitMs: () => lastKeyCommitMs,
    applyEditIntent: (intentJson: string) => {
      const t0 = performance.now();
      const changed = editor.apply_edit_intent(intentJson);
      flushPostDispatch();
      if (changed) {
        scheduleRender();
      }
      const commitMs = performance.now() - t0;
      lastKeyCommitMs = commitMs;
      return { changed, commitMs };
    },
    prepareRenderFrame: () => {
      const t0 = performance.now();
      editor.rebuild_frame();
      const views = view.prepareFrameViews(editor);
      const prepareMs = performance.now() - t0;
      return {
        prepareMs,
        bgFloats: views.bgAll.length,
        glyphFloats: views.glyphAll.length,
        primitiveFloats: views.primitiveAll.length,
        overlayFloats: views.overlayAll.length,
      };
    },
    forceRender: () => {
      editor.rebuild_frame();
      renderNow();
    },
  };

  settingsBtn?.addEventListener('click', () => {
    editor.apply_edit_intent(
      JSON.stringify({ Command: { name: 'settings.toggle', args: [] } }),
    );
    flushPostDispatch();
    scheduleRender();
    if (activeViewKind === 'webgl2' || !editor.active_overlay_json()) {
      focusActiveView();
    }
  });
  saveBtn?.addEventListener('click', () => {
    void saveActiveDocument();
  });
  viewToggleBtn?.addEventListener('click', () => {
    setActiveViewKind(activeViewKind === 'dom-touch' ? 'webgl2' : 'dom-touch');
  });
  filesBtn?.addEventListener('click', () => {
    editor.apply_edit_intent(
      JSON.stringify({ Command: { name: 'file_browser.toggle', args: [] } }),
    );
    flushPostDispatch();
    scheduleRender();
    if (!editor.active_overlay_json()) {
      focusActiveView();
    }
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

  const toggleCommandPalette = (): void => {
    editor.apply_edit_intent(
      JSON.stringify({ Command: { name: 'palette.toggle', args: [] } }),
    );
    flushPostDispatch();
    scheduleRender();
    if (activeViewKind === 'webgl2' || !editor.active_overlay_json()) {
      focusActiveView();
    }
  };

  const keyboard = new KeyboardController({
    target: canvas,
    onKeyChord: (intent, nowMs) => {
      const t0 = performance.now();
      if (editor.apply_key_chord(JSON.stringify(intent), nowMs)) {
        flushPostDispatch();
        scheduleTimeoutTick();
        scheduleRender();
      } else {
        void pumpOutboundRequests();
      }
      lastKeyCommitMs = performance.now() - t0;
    },
    onTextCommit: (intent, nowMs) => {
      const t0 = performance.now();
      if (editor.apply_text_intent(JSON.stringify(intent), nowMs)) {
        flushPostDispatch();
        scheduleRender();
      }
      lastKeyCommitMs = performance.now() - t0;
    },
    onSave: () => {
      void saveActiveDocument();
    },
    onCommandPalette: toggleCommandPalette,
    onCopy: () => editor.copy_selection_text() ?? null,
    onPasteText: (text, nowMs) => {
      if (editor.paste_clipboard_text(text, nowMs)) {
        flushPostDispatch();
        scheduleRender();
      }
    },
  });

  const handleGlobalKeyDown = (ev: KeyboardEvent): void => {
    if (ev.defaultPrevented) return;
    if ((ev.metaKey || ev.ctrlKey) && !ev.altKey && ev.key.toLowerCase() === 'k') {
      ev.preventDefault();
      toggleCommandPalette();
    }
  };
  window.addEventListener('keydown', handleGlobalKeyDown);

  const mouse = new MouseController({
    canvas,
    metricsCache,
    onPointerDown: (xPx, yPx, button, shift, ctrl, alt) => {
      if (editor.pointer_down(xPx, yPx, button, shift, ctrl, alt)) {
        flushPostDispatch();
        scheduleRender();
      }
    },
    onPointerMove: (xPx, yPx) => {
      if (editor.pointer_move(xPx, yPx)) {
        scheduleRender();
      }
    },
    onPointerUp: (xPx, yPx) => {
      if (editor.pointer_up(xPx, yPx)) {
        scheduleRender();
      }
    },
    onWheel: (xPx, yPx, deltaRows, deltaCols) => {
      if (editor.wheel_scroll(xPx, yPx, deltaRows, deltaCols)) {
        flushPostDispatch();
        scheduleRender();
      }
    },
  });

  const syncClipboardFromBrowser = (): void => {
    void navigator.clipboard
      ?.readText?.()
      .then((text) => {
        if (typeof text === 'string') {
          editor.dispatch_command('clipboard.set', JSON.stringify([text]), performance.now());
        }
      })
      .catch(() => {});
  };
  window.addEventListener('focus', syncClipboardFromBrowser);
  canvas.addEventListener('focus', syncClipboardFromBrowser);

  const resizeObserver = new ResizeObserver(() => {
    syncLayout();
  });
  resizeObserver.observe(canvas);
  resizeObserver.observe(domTouchEl);
  window.addEventListener('resize', syncLayout);
  window.addEventListener('pagehide', (ev) => {
    if (!ev.persisted) {
      window.removeEventListener('keydown', handleGlobalKeyDown);
      window.removeEventListener('focus', syncClipboardFromBrowser);
      canvas.removeEventListener('focus', syncClipboardFromBrowser);
      keyboard.dispose();
      mouse.dispose();
      void sessionLock.dispose();
    }
  });

  if (!offline) {
    try {
      await client.connect();
      const cfgResp = await client.request('get_config');
      if (cfgResp.kind === 'config') {
        const cfgObj = cfgResp.result as {
          theme?: { name?: string };
          plugin_settings?: Record<string, unknown>;
          enabled_plugins?: string[];
          disabled_plugins?: string[];
        };
        const hasDaemonOverrides =
          (cfgObj.theme?.name !== undefined && cfgObj.theme.name !== 'slimvim-default') ||
          Boolean(cfgObj.plugin_settings && 'ui' in cfgObj.plugin_settings) ||
          (cfgObj.enabled_plugins?.length ?? 0) > 0 ||
          (cfgObj.disabled_plugins?.length ?? 0) > 0;
        await applySystemResponse({ ...cfgResp, id: null }, undefined, undefined, hasDaemonOverrides);
        await pumpOutboundRequests();
        if (!hasDaemonOverrides && storedLocalPrefsRaw) {
          try {
            editor.apply_local_ui_prefs_json(storedLocalPrefsRaw);
            domTouchView.applyThemeVars(editor);
            applyUiSettingsToViews(true);
            syncLayout();
          } catch {
            // Ignore malformed stored prefs
          }
        }
      }
      let rootUri: string | null = null;
      const healthResp = await fetch('/health');
      if (healthResp.ok) {
        const health = (await healthResp.json()) as HealthPayload;
        rootUri = toFileUri(health.workspace_root);
        editor.set_workspace_root(rootUri);
        await client.watch(rootUri, true);
        watchingActive = true;
      }
      if (!recoveryActive) {
        const targetUri = await resolveDefaultTargetUri(rootUri);
        if (targetUri) {
          const alreadyRestoredDirty =
            editor.has_open_buffer(targetUri) && editor.is_buffer_dirty(targetUri);
          if (!alreadyRestoredDirty) {
            await openFile(targetUri);
            scheduleIdleSyntax();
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
