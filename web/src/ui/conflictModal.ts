import type { BaseRevision } from '../net/systemClient';

export type DiffLineKind = 'context' | 'local_only' | 'remote_only';

export interface DiffLine {
  kind: DiffLineKind;
  local_line: number | null;
  remote_line: number | null;
  text: string;
}

export interface DiffSummary {
  unchanged_lines: number;
  local_only_lines: number;
  remote_only_lines: number;
  lines: DiffLine[];
}

export interface ConflictModalState {
  uri: string;
  source: 'write_cas' | 'external_watch';
  exists_on_disk: boolean;
  loading_remote: boolean;
  message: string;
  expected_base: BaseRevision | null;
  current_base: BaseRevision | null;
  local_text: string;
  remote_text: string | null;
  diff: DiffSummary;
  modal_error: string | null;
}

export interface ExternalChangeFlag {
  uri: string;
  kind: 'modified' | 'removed';
  remote_base: BaseRevision | null;
  remote_text: string | null;
  message: string;
}

export interface ErrorNotice {
  id: number;
  code: string;
  title: string;
  message: string;
  uri: string | null;
}

export interface ConflictSnapshot {
  active_conflict: ConflictModalState | null;
  external_changes: ExternalChangeFlag[];
  notices: ErrorNotice[];
}

export interface ConflictActionCallbacks {
  onDiff: (uri: string) => void;
  onKeepLocal: (uri: string) => void;
  onAdoptRemote: (uri: string) => void;
  onSaveAs: (sourceUri: string, destinationPathOrUri: string) => void;
  onDismissConflict: () => void;
  onDismissExternal: (uri: string) => void;
  onDismissNotice: (id: number) => void;
}

function suggestSaveAsUri(uri: string): string {
  const slashIdx = uri.lastIndexOf('/');
  const dir = slashIdx >= 0 ? uri.slice(0, slashIdx + 1) : '';
  const name = slashIdx >= 0 ? uri.slice(slashIdx + 1) : uri;
  const dotIdx = name.lastIndexOf('.');
  if (dotIdx > 0) {
    return `${dir}${name.slice(0, dotIdx)}.copy${name.slice(dotIdx)}`;
  }
  return `${dir}${name || 'untitled'}.copy`;
}

export class ConflictModalController {
  private readonly appRoot: HTMLElement;
  private readonly returnFocus: () => { focus: () => void };
  private readonly callbacks: ConflictActionCallbacks;

  private readonly backdrop: HTMLDivElement;
  private readonly dialog: HTMLDivElement;
  private readonly titleEl: HTMLHeadingElement;
  private readonly uriEl: HTMLDivElement;
  private readonly statusEl: HTMLParagraphElement;
  private readonly errorEl: HTMLDivElement;
  private readonly diffSummaryEl: HTMLDivElement;
  private readonly diffBodyEl: HTMLDivElement;
  private readonly diffSectionEl: HTMLDivElement;
  private readonly diffBtn: HTMLButtonElement;
  private readonly keepLocalBtn: HTMLButtonElement;
  private readonly adoptRemoteBtn: HTMLButtonElement;
  private readonly saveAsForm: HTMLFormElement;
  private readonly saveAsInput: HTMLInputElement;
  private readonly saveAsBtn: HTMLButtonElement;
  private readonly dismissBtn: HTMLButtonElement;

  private readonly externalBannerEl: HTMLElement | null;
  private readonly externalTextEl: HTMLElement | null;
  private readonly externalDiffBtn: HTMLButtonElement | null;
  private readonly externalAdoptBtn: HTMLButtonElement | null;
  private readonly externalKeepBtn: HTMLButtonElement | null;
  private readonly externalDismissBtn: HTMLButtonElement | null;

  private readonly noticeBannerEl: HTMLElement | null;
  private readonly noticeTextEl: HTMLElement | null;
  private readonly noticeDismissBtn: HTMLButtonElement | null;

  private currentConflictUri: string | null = null;
  private currentConflictExistsOnDisk = true;
  private currentConflictLoadingRemote = false;
  private currentExternalUri: string | null = null;
  private currentNoticeId: number | null = null;
  private diffVisible = true;
  private wasOpen = false;
  private busy = false;
  private readOnly = false;

  constructor(options: {
    appRoot: HTMLElement;
    returnFocusEl: HTMLElement | (() => { focus: () => void });
    callbacks: ConflictActionCallbacks;
  }) {
    this.appRoot = options.appRoot;
    const focusTarget = options.returnFocusEl;
    this.returnFocus = typeof focusTarget === 'function' ? focusTarget : () => focusTarget;
    this.callbacks = options.callbacks;

    this.externalBannerEl = document.getElementById('external-banner');
    this.externalTextEl = document.getElementById('external-banner-text');
    this.externalDiffBtn = document.getElementById('external-diff-btn') as HTMLButtonElement | null;
    this.externalAdoptBtn = document.getElementById('external-adopt-btn') as HTMLButtonElement | null;
    this.externalKeepBtn = document.getElementById('external-keep-btn') as HTMLButtonElement | null;
    this.externalDismissBtn = document.getElementById('external-dismiss-btn') as HTMLButtonElement | null;

    this.noticeBannerEl = document.getElementById('notice-banner');
    this.noticeTextEl = document.getElementById('notice-banner-text');
    this.noticeDismissBtn = document.getElementById('notice-dismiss-btn') as HTMLButtonElement | null;

    this.backdrop = document.createElement('div');
    this.backdrop.id = 'conflict-modal-backdrop';
    this.backdrop.className = 'conflict-modal-backdrop';
    this.backdrop.hidden = true;

    this.dialog = document.createElement('div');
    this.dialog.id = 'conflict-modal';
    this.dialog.className = 'conflict-modal';
    this.dialog.setAttribute('role', 'dialog');
    this.dialog.setAttribute('aria-modal', 'true');
    this.dialog.setAttribute('aria-labelledby', 'conflict-modal-title');

    const header = document.createElement('div');
    header.className = 'conflict-modal-header';

    const titleWrap = document.createElement('div');
    titleWrap.className = 'conflict-modal-title-wrap';
    this.titleEl = document.createElement('h2');
    this.titleEl.id = 'conflict-modal-title';
    this.titleEl.className = 'conflict-modal-title';
    this.titleEl.textContent = 'Save Conflict';
    this.uriEl = document.createElement('div');
    this.uriEl.className = 'conflict-modal-uri';
    titleWrap.append(this.titleEl, this.uriEl);

    this.dismissBtn = document.createElement('button');
    this.dismissBtn.type = 'button';
    this.dismissBtn.className = 'conflict-btn';
    this.dismissBtn.dataset.conflictAction = 'dismiss';
    this.dismissBtn.textContent = 'Dismiss';
    header.append(titleWrap, this.dismissBtn);

    this.statusEl = document.createElement('p');
    this.statusEl.className = 'conflict-modal-status';

    this.errorEl = document.createElement('div');
    this.errorEl.className = 'conflict-modal-error';
    this.errorEl.setAttribute('role', 'alert');
    this.errorEl.hidden = true;

    this.diffSectionEl = document.createElement('div');
    this.diffSectionEl.className = 'conflict-diff-section';
    this.diffSummaryEl = document.createElement('div');
    this.diffSummaryEl.className = 'conflict-diff-summary';
    this.diffBodyEl = document.createElement('div');
    this.diffBodyEl.className = 'conflict-diff-body';
    this.diffBodyEl.setAttribute('data-conflict-diff', 'true');
    this.diffSectionEl.append(this.diffSummaryEl, this.diffBodyEl);

    const actions = document.createElement('div');
    actions.className = 'conflict-modal-actions';

    this.diffBtn = document.createElement('button');
    this.diffBtn.type = 'button';
    this.diffBtn.className = 'conflict-btn';
    this.diffBtn.dataset.conflictAction = 'diff';
    this.diffBtn.textContent = 'Diff';

    this.keepLocalBtn = document.createElement('button');
    this.keepLocalBtn.type = 'button';
    this.keepLocalBtn.className = 'conflict-btn conflict-btn--accent';
    this.keepLocalBtn.dataset.conflictAction = 'keep-local';
    this.keepLocalBtn.textContent = 'Keep Local';

    this.adoptRemoteBtn = document.createElement('button');
    this.adoptRemoteBtn.type = 'button';
    this.adoptRemoteBtn.className = 'conflict-btn';
    this.adoptRemoteBtn.dataset.conflictAction = 'adopt-remote';
    this.adoptRemoteBtn.textContent = 'Adopt Remote';

    actions.append(this.diffBtn, this.keepLocalBtn, this.adoptRemoteBtn);

    this.saveAsForm = document.createElement('form');
    this.saveAsForm.className = 'conflict-save-as-form';
    this.saveAsInput = document.createElement('input');
    this.saveAsInput.id = 'conflict-save-as-input';
    this.saveAsInput.type = 'text';
    this.saveAsInput.className = 'conflict-save-as-input';
    this.saveAsInput.placeholder = 'file:///path/to/copy.txt';
    this.saveAsInput.setAttribute('aria-label', 'Save As destination URI');

    this.saveAsBtn = document.createElement('button');
    this.saveAsBtn.type = 'submit';
    this.saveAsBtn.className = 'conflict-btn';
    this.saveAsBtn.dataset.conflictAction = 'save-as';
    this.saveAsBtn.textContent = 'Save As';
    this.saveAsForm.append(this.saveAsInput, this.saveAsBtn);

    this.dialog.append(
      header,
      this.statusEl,
      this.errorEl,
      this.diffSectionEl,
      actions,
      this.saveAsForm,
    );
    this.backdrop.append(this.dialog);
    document.body.append(this.backdrop);

    this.bindEvents();
  }

  private bindEvents(): void {
    this.diffBtn.addEventListener('click', () => {
      if (!this.currentConflictUri) return;
      this.diffVisible = !this.diffVisible;
      this.diffSectionEl.hidden = !this.diffVisible;
      this.diffBtn.setAttribute('aria-expanded', String(this.diffVisible));
      if (this.diffVisible) {
        this.callbacks.onDiff(this.currentConflictUri);
      }
    });

    this.keepLocalBtn.addEventListener('click', () => {
      if (!this.currentConflictUri || this.busy || this.readOnly) return;
      this.callbacks.onKeepLocal(this.currentConflictUri);
    });

    this.adoptRemoteBtn.addEventListener('click', () => {
      if (!this.currentConflictUri || this.busy || this.readOnly) return;
      this.callbacks.onAdoptRemote(this.currentConflictUri);
    });

    this.saveAsForm.addEventListener('submit', (ev) => {
      ev.preventDefault();
      if (!this.currentConflictUri || this.busy || this.readOnly) return;
      const dest = this.saveAsInput.value.trim();
      if (!dest) {
        this.errorEl.textContent = 'Enter a destination file:// URI or path.';
        this.errorEl.hidden = false;
        this.saveAsInput.focus();
        return;
      }
      this.callbacks.onSaveAs(this.currentConflictUri, dest);
    });

    this.dismissBtn.addEventListener('click', () => {
      this.callbacks.onDismissConflict();
    });

    this.dialog.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') {
        ev.preventDefault();
        this.callbacks.onDismissConflict();
      }
    });

    this.externalDiffBtn?.addEventListener('click', () => {
      if (this.currentExternalUri) {
        this.diffVisible = true;
        this.callbacks.onDiff(this.currentExternalUri);
      }
    });
    this.externalAdoptBtn?.addEventListener('click', () => {
      if (this.currentExternalUri && !this.busy && !this.readOnly) {
        this.callbacks.onAdoptRemote(this.currentExternalUri);
      }
    });
    this.externalKeepBtn?.addEventListener('click', () => {
      if (this.currentExternalUri && !this.busy && !this.readOnly) {
        this.callbacks.onKeepLocal(this.currentExternalUri);
      }
    });
    this.externalDismissBtn?.addEventListener('click', () => {
      if (this.currentExternalUri) {
        this.callbacks.onDismissExternal(this.currentExternalUri);
      }
    });
    this.noticeDismissBtn?.addEventListener('click', () => {
      if (this.currentNoticeId !== null) {
        this.callbacks.onDismissNotice(this.currentNoticeId);
      }
    });
  }

  private syncActionButtons(): void {
    const mutatingDisabled = this.busy || this.readOnly;
    this.keepLocalBtn.disabled = mutatingDisabled;
    this.saveAsBtn.disabled = mutatingDisabled;
    this.adoptRemoteBtn.disabled =
      mutatingDisabled || !this.currentConflictExistsOnDisk || this.currentConflictLoadingRemote;
    if (this.externalAdoptBtn) {
      this.externalAdoptBtn.disabled = mutatingDisabled;
    }
    if (this.externalKeepBtn) {
      this.externalKeepBtn.disabled = mutatingDisabled;
    }
  }

  setBusy(busy: boolean): void {
    this.busy = busy;
    this.syncActionButtons();
  }

  setReadOnly(readOnly: boolean): void {
    this.readOnly = readOnly;
    this.syncActionButtons();
  }

  render(snapshot: ConflictSnapshot, activeUri: string | null, readOnly = this.readOnly): void {
    this.readOnly = readOnly;
    this.renderNotices(snapshot.notices);
    this.renderExternalBanner(snapshot.external_changes, activeUri);
    this.renderModal(snapshot.active_conflict);
    this.syncActionButtons();
  }

  private renderNotices(notices: ErrorNotice[]): void {
    if (!this.noticeBannerEl || !this.noticeTextEl) return;
    const latest = notices.length > 0 ? notices[notices.length - 1] : null;
    if (!latest) {
      this.currentNoticeId = null;
      this.noticeBannerEl.hidden = true;
      return;
    }
    this.currentNoticeId = latest.id;
    const uriSuffix = latest.uri ? ` (${latest.uri})` : '';
    this.noticeTextEl.textContent = `${latest.title}${uriSuffix}: ${latest.message}`;
    this.noticeBannerEl.dataset.errorCode = latest.code;
    this.noticeBannerEl.hidden = false;
  }

  private renderExternalBanner(changes: ExternalChangeFlag[], activeUri: string | null): void {
    if (!this.externalBannerEl || !this.externalTextEl) return;
    const flag =
      (activeUri ? changes.find((c) => c.uri === activeUri) : undefined) ?? changes[0] ?? null;
    if (!flag) {
      this.currentExternalUri = null;
      this.externalBannerEl.hidden = true;
      return;
    }
    this.currentExternalUri = flag.uri;
    this.externalBannerEl.dataset.externalKind = flag.kind;
    this.externalTextEl.textContent = flag.message;
    if (this.externalAdoptBtn) {
      this.externalAdoptBtn.hidden = flag.kind === 'removed';
    }
    if (this.externalDiffBtn) {
      this.externalDiffBtn.hidden = flag.kind === 'removed';
    }
    this.externalBannerEl.hidden = false;
  }

  private renderModal(conflict: ConflictModalState | null): void {
    if (!conflict) {
      this.currentConflictUri = null;
      this.currentConflictExistsOnDisk = true;
      this.currentConflictLoadingRemote = false;
      this.backdrop.hidden = true;
      this.appRoot.inert = false;
      if (this.wasOpen) {
        this.wasOpen = false;
        this.returnFocus().focus();
      }
      return;
    }

    const isNewOpen = !this.wasOpen || this.currentConflictUri !== conflict.uri;
    this.currentConflictUri = conflict.uri;
    this.backdrop.hidden = false;
    this.appRoot.inert = true;

    if (!conflict.exists_on_disk) {
      this.titleEl.textContent = 'File Deleted on Disk';
      this.statusEl.textContent =
        'This file no longer exists on disk. Keep Local to recreate it, Save As to write a new copy, or Dismiss.';
    } else if (conflict.source === 'external_watch') {
      this.titleEl.textContent = 'External Modification';
      this.statusEl.textContent = conflict.message;
    } else {
      this.titleEl.textContent = 'Save Conflict';
      this.statusEl.textContent = conflict.message;
    }

    this.uriEl.textContent = conflict.uri;
    if (isNewOpen) {
      this.saveAsInput.value = suggestSaveAsUri(conflict.uri);
      this.diffVisible = true;
    }

    if (conflict.modal_error) {
      this.errorEl.textContent = conflict.modal_error;
      this.errorEl.hidden = false;
    } else {
      this.errorEl.textContent = '';
      this.errorEl.hidden = true;
    }

    this.currentConflictExistsOnDisk = conflict.exists_on_disk;
    this.currentConflictLoadingRemote = conflict.loading_remote;

    this.diffSectionEl.hidden = !this.diffVisible;
    this.diffBtn.setAttribute('aria-expanded', String(this.diffVisible));

    if (conflict.loading_remote) {
      this.diffSummaryEl.textContent = 'Loading current file from disk...';
      this.diffBodyEl.replaceChildren();
    } else {
      const { unchanged_lines, local_only_lines, remote_only_lines, lines } = conflict.diff;
      this.diffSummaryEl.textContent = `${unchanged_lines} unchanged, ${local_only_lines} local-only (-), ${remote_only_lines} remote-only (+)`;
      const fragment = document.createDocumentFragment();
      for (const line of lines) {
        const row = document.createElement('div');
        row.className = `conflict-diff-line conflict-diff-line--${line.kind}`;

        const gutter = document.createElement('span');
        gutter.className = 'conflict-diff-gutter';
        const lnum = line.local_line !== null ? String(line.local_line) : '';
        const rnum = line.remote_line !== null ? String(line.remote_line) : '';
        const marker =
          line.kind === 'local_only' ? '-' : line.kind === 'remote_only' ? '+' : ' ';
        gutter.textContent = `${lnum.padStart(3, ' ')} ${rnum.padStart(3, ' ')} ${marker}`;

        const text = document.createElement('span');
        text.className = 'conflict-diff-text';
        text.textContent = line.text;

        row.append(gutter, text);
        fragment.append(row);
      }
      this.diffBodyEl.replaceChildren(fragment);
    }

    if (!this.wasOpen) {
      this.wasOpen = true;
      this.keepLocalBtn.focus();
    }
  }
}
