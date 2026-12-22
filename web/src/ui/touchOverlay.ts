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

export interface TouchOverlayCallbacks {
  onCommand: (name: string, args?: string[]) => void;
  onCommands?: (commands: ReadonlyArray<readonly [string, string[]?]>) => void;
  onKeyChord: (key: string) => void;
  onClose: () => void;
}

type FileBrowserSubMode = 'browse' | 'create' | 'rename' | 'delete';

function detectFileBrowserSubMode(spec: OverlaySpecDto): FileBrowserSubMode {
  if (spec.prompt === 'create> ') return 'create';
  if (spec.prompt === 'rename> ') return 'rename';
  if (spec.prompt.startsWith('delete ')) return 'delete';
  return 'browse';
}

export class TouchOverlayController {
  private readonly root: HTMLElement;
  private readonly callbacks: TouchOverlayCallbacks;
  private activeModeKey: string | null = null;
  private activeSpec: OverlaySpecDto | null = null;
  private titleEl: HTMLElement | null = null;
  private promptEl: HTMLElement | null = null;
  private confirmMsgEl: HTMLElement | null = null;
  private inputEl: HTMLInputElement | null = null;
  private listEl: HTMLUListElement | null = null;
  private actionButtons = new Map<string, HTMLButtonElement>();

  constructor(root: HTMLElement, callbacks: TouchOverlayCallbacks) {
    this.root = root;
    this.callbacks = callbacks;

    this.root.addEventListener('click', (ev) => {
      if (ev.target === this.root) {
        this.dismissCurrentOverlay();
      }
    });
  }

  render(spec: OverlaySpecDto | null, isReadOnly: boolean): void {
    if (!spec) {
      this.activeModeKey = null;
      this.activeSpec = null;
      this.titleEl = null;
      this.promptEl = null;
      this.confirmMsgEl = null;
      this.inputEl = null;
      this.listEl = null;
      this.actionButtons.clear();
      this.root.classList.remove('lsp-overlay--touch');
      this.root.hidden = true;
      this.root.replaceChildren();
      return;
    }

    this.activeSpec = spec;
    this.root.classList.add('lsp-overlay--touch');
    this.root.hidden = false;

    const isFileBrowser = spec.id === 'file_browser.overlay';
    const isPicker = spec.id === 'picker.overlay';
    const isCommandPalette = spec.id === 'command_palette.overlay';
    const isWhichKey = spec.id === 'which_key.overlay';
    const isSettings = spec.id === 'settings.overlay';
    const isCmdLine = spec.kind === 'command_line';
    const fbSubMode = isFileBrowser ? detectFileBrowserSubMode(spec) : 'browse';
    const modeKey = isFileBrowser
      ? `${spec.id}:${fbSubMode}`
      : isCmdLine
        ? `${spec.id}:cmdline`
        : `${spec.id}:${spec.kind}`;

    if (modeKey !== this.activeModeKey) {
      this.rebuildStructure(
        modeKey,
        spec,
        isFileBrowser,
        isPicker,
        isCommandPalette,
        isSettings,
        isCmdLine,
        fbSubMode,
      );
    }

    if (this.titleEl) {
      this.titleEl.textContent = spec.title;
    }
    if (this.promptEl) {
      if (isFileBrowser && fbSubMode === 'browse') {
        this.promptEl.textContent = '/';
      } else {
        this.promptEl.textContent = spec.prompt;
      }
    }
    if (this.confirmMsgEl && isFileBrowser && fbSubMode === 'delete') {
      this.confirmMsgEl.textContent = spec.prompt;
    }
    if (this.inputEl && document.activeElement !== this.inputEl) {
      this.inputEl.value = spec.input;
    }

    if (isFileBrowser) {
      this.updateFileBrowserButtonStates(spec, fbSubMode, isReadOnly);
    } else if (isSettings) {
      const saveBtn = this.actionButtons.get('save');
      if (saveBtn) saveBtn.disabled = isReadOnly;
    }

    if (this.listEl) {
      this.renderListItems(
        spec,
        isFileBrowser,
        isPicker,
        isCommandPalette,
        isWhichKey,
        isSettings,
        fbSubMode,
        isReadOnly,
      );
    }
  }

  clearState(): void {
    this.activeModeKey = null;
    this.activeSpec = null;
    this.titleEl = null;
    this.promptEl = null;
    this.confirmMsgEl = null;
    this.inputEl = null;
    this.listEl = null;
    this.actionButtons.clear();
    this.root.classList.remove('lsp-overlay--touch');
  }

  private dispatchCommands(commands: ReadonlyArray<readonly [string, string[]?]>): void {
    if (this.callbacks.onCommands) {
      this.callbacks.onCommands(commands);
    } else {
      for (const [name, args] of commands) {
        this.callbacks.onCommand(name, args);
      }
    }
  }

  private dismissCurrentOverlay(): void {
    if (!this.activeSpec) return;
    if (this.activeSpec.id === 'file_browser.overlay') {
      this.callbacks.onCommand('file_browser.close');
    } else if (this.activeSpec.id === 'picker.overlay') {
      this.callbacks.onCommand('picker.close');
    } else if (this.activeSpec.id === 'command_palette.overlay') {
      this.callbacks.onCommand('palette.close');
    } else if (this.activeSpec.id === 'which_key.overlay') {
      this.callbacks.onCommand('which_key.close');
    } else if (this.activeSpec.id === 'settings.overlay') {
      this.callbacks.onCommand('settings.close');
    } else {
      this.callbacks.onKeyChord('Escape');
    }
    this.callbacks.onClose();
  }

  private rebuildStructure(
    modeKey: string,
    spec: OverlaySpecDto,
    isFileBrowser: boolean,
    isPicker: boolean,
    isCommandPalette: boolean,
    isSettings: boolean,
    isCmdLine: boolean,
    fbSubMode: FileBrowserSubMode,
  ): void {
    this.activeModeKey = modeKey;
    this.actionButtons.clear();
    this.promptEl = null;
    this.confirmMsgEl = null;
    this.inputEl = null;
    this.listEl = null;

    const panel = document.createElement('div');
    panel.className = 'touch-overlay-panel';
    panel.dataset.overlayId = spec.id;
    panel.dataset.overlaySubmode = fbSubMode;

    const header = document.createElement('div');
    header.className = 'touch-overlay-header';
    const titleEl = document.createElement('div');
    titleEl.className = 'touch-overlay-title';
    titleEl.textContent = spec.title;
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'touch-overlay-close';
    closeBtn.setAttribute('aria-label', 'Close');
    closeBtn.textContent = '×';
    closeBtn.addEventListener('click', () => {
      this.dismissCurrentOverlay();
    });
    header.append(titleEl, closeBtn);
    panel.appendChild(header);

    if (isFileBrowser) {
      this.buildFileBrowserControls(panel, fbSubMode);
    } else if (isSettings) {
      this.buildSettingsControls(panel);
    } else if (isPicker || isCommandPalette || isCmdLine) {
      this.buildGenericInputControls(panel, spec, isPicker, isCommandPalette, isCmdLine);
    }

    if (!(isFileBrowser && fbSubMode === 'delete') && spec.kind !== 'popup' && !isCmdLine) {
      const listEl = document.createElement('ul');
      listEl.className = 'touch-overlay-list';
      panel.appendChild(listEl);
      this.listEl = listEl;
    } else if (spec.kind === 'popup') {
      const bodyEl = document.createElement('div');
      bodyEl.className = 'touch-overlay-confirm-msg';
      bodyEl.textContent = spec.input;
      panel.appendChild(bodyEl);
    }

    this.root.replaceChildren(panel);
    this.titleEl = titleEl;

    if (isFileBrowser && (fbSubMode === 'create' || fbSubMode === 'rename')) {
      (this.inputEl as HTMLInputElement | null)?.focus();
    }
  }

  private buildFileBrowserControls(panel: HTMLElement, subMode: FileBrowserSubMode): void {
    const actions = document.createElement('div');
    actions.className = 'touch-overlay-actions';

    const addBtn = (
      key: string,
      label: string,
      variant: 'default' | 'accent' | 'danger',
      onClick: () => void,
    ): void => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className =
        variant === 'accent'
          ? 'touch-overlay-btn touch-overlay-btn--accent'
          : variant === 'danger'
            ? 'touch-overlay-btn touch-overlay-btn--danger'
            : 'touch-overlay-btn';
      btn.dataset.fbAction = key;
      btn.textContent = label;
      btn.addEventListener('click', onClick);
      actions.appendChild(btn);
      this.actionButtons.set(key, btn);
    };

    if (subMode === 'browse') {
      addBtn('up', 'Up ..', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['up']);
      });
      addBtn('create', 'New', 'accent', () => {
        this.callbacks.onCommand('file_browser.action', ['create']);
      });
      addBtn('rename', 'Rename', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['rename']);
      });
      addBtn('split_horizontal', 'Split H', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['split_horizontal']);
      });
      addBtn('split_vertical', 'Split V', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['split_vertical']);
      });
      addBtn('delete', 'Delete', 'danger', () => {
        this.callbacks.onCommand('file_browser.action', ['delete']);
      });
      panel.appendChild(actions);

      const inputRow = document.createElement('div');
      inputRow.className = 'touch-overlay-input-row';
      const promptEl = document.createElement('span');
      promptEl.className = 'touch-overlay-prompt';
      promptEl.textContent = '/';
      const inputEl = document.createElement('input');
      inputEl.type = 'search';
      inputEl.className = 'touch-overlay-input';
      inputEl.placeholder = 'Filter files...';
      inputEl.setAttribute('aria-label', 'Filter files');
      inputEl.addEventListener('input', () => {
        this.callbacks.onCommand('file_browser.action', ['set_filter', inputEl.value]);
      });
      inputEl.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          this.callbacks.onCommand('file_browser.activate');
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          if (inputEl.value.length > 0) {
            inputEl.value = '';
            this.callbacks.onCommand('file_browser.action', ['set_filter', '']);
          } else {
            this.dismissCurrentOverlay();
          }
        }
      });
      inputRow.append(promptEl, inputEl);
      panel.appendChild(inputRow);
      this.promptEl = promptEl;
      this.inputEl = inputEl;
    } else if (subMode === 'create' || subMode === 'rename') {
      const inputRow = document.createElement('div');
      inputRow.className = 'touch-overlay-input-row';
      const promptEl = document.createElement('span');
      promptEl.className = 'touch-overlay-prompt';
      const inputEl = document.createElement('input');
      inputEl.type = 'text';
      inputEl.className = 'touch-overlay-input';
      inputEl.placeholder = subMode === 'create' ? 'New file name...' : 'New name...';
      inputEl.setAttribute('aria-label', subMode === 'create' ? 'New file name' : 'Rename target');
      inputEl.addEventListener('input', () => {
        this.callbacks.onCommand('file_browser.action', ['set_input', inputEl.value]);
      });
      inputEl.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          this.callbacks.onCommand('file_browser.action', ['confirm']);
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          this.callbacks.onCommand('file_browser.action', ['cancel']);
        }
      });
      inputRow.append(promptEl, inputEl);
      panel.appendChild(inputRow);
      this.promptEl = promptEl;
      this.inputEl = inputEl;

      addBtn('confirm', subMode === 'create' ? 'Create' : 'Rename', 'accent', () => {
        this.callbacks.onCommand('file_browser.action', ['confirm']);
      });
      addBtn('cancel', 'Cancel', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['cancel']);
      });
      panel.appendChild(actions);
    } else {
      const msgEl = document.createElement('div');
      msgEl.className = 'touch-overlay-confirm-msg';
      panel.appendChild(msgEl);
      this.confirmMsgEl = msgEl;

      addBtn('confirm', 'Confirm Delete', 'danger', () => {
        this.callbacks.onCommand('file_browser.action', ['confirm']);
      });
      addBtn('cancel', 'Cancel', 'default', () => {
        this.callbacks.onCommand('file_browser.action', ['cancel']);
      });
      panel.appendChild(actions);
    }
  }

  private buildSettingsControls(panel: HTMLElement): void {
    const actions = document.createElement('div');
    actions.className = 'touch-overlay-actions';

    const saveBtn = document.createElement('button');
    saveBtn.type = 'button';
    saveBtn.className = 'touch-overlay-btn touch-overlay-btn--accent';
    saveBtn.dataset.settingsAction = 'save';
    saveBtn.textContent = 'Save .slimvim.toml';
    saveBtn.addEventListener('click', () => {
      this.callbacks.onCommand('settings.save');
    });
    this.actionButtons.set('save', saveBtn);

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'touch-overlay-btn';
    closeBtn.dataset.settingsAction = 'close';
    closeBtn.textContent = 'Close';
    closeBtn.addEventListener('click', () => {
      this.dismissCurrentOverlay();
    });

    actions.append(saveBtn, closeBtn);
    panel.appendChild(actions);
  }

  private buildGenericInputControls(
    panel: HTMLElement,
    spec: OverlaySpecDto,
    isPicker: boolean,
    isCommandPalette: boolean,
    isCmdLine: boolean,
  ): void {
    const inputRow = document.createElement('div');
    inputRow.className = 'touch-overlay-input-row';
    const promptEl = document.createElement('span');
    promptEl.className = 'touch-overlay-prompt';
    promptEl.textContent = spec.prompt;
    const inputEl = document.createElement('input');
    inputEl.type = 'text';
    inputEl.className = 'touch-overlay-input';
    inputEl.placeholder = isCommandPalette
      ? 'Filter commands...'
      : isPicker
        ? 'Filter...'
        : 'Command...';
    inputEl.value = spec.input;
    inputEl.addEventListener('input', () => {
      if (isPicker) {
        this.callbacks.onCommand('picker.set_query', [inputEl.value]);
      } else if (isCommandPalette) {
        this.callbacks.onCommand('palette.set_query', [inputEl.value]);
      }
    });
    inputEl.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') {
        ev.preventDefault();
        if (isPicker) {
          this.callbacks.onCommand('picker.confirm');
        } else if (isCommandPalette) {
          this.callbacks.onCommand('palette.confirm');
        } else {
          this.callbacks.onKeyChord('Enter');
        }
      } else if (ev.key === 'Escape') {
        ev.preventDefault();
        this.dismissCurrentOverlay();
      }
    });
    inputRow.append(promptEl, inputEl);
    panel.appendChild(inputRow);
    this.promptEl = promptEl;
    this.inputEl = inputEl;

    if (isCmdLine) {
      const actions = document.createElement('div');
      actions.className = 'touch-overlay-actions';
      const runBtn = document.createElement('button');
      runBtn.type = 'button';
      runBtn.className = 'touch-overlay-btn touch-overlay-btn--accent';
      runBtn.textContent = 'Run';
      runBtn.addEventListener('click', () => {
        this.callbacks.onKeyChord('Enter');
      });
      const cancelBtn = document.createElement('button');
      cancelBtn.type = 'button';
      cancelBtn.className = 'touch-overlay-btn';
      cancelBtn.textContent = 'Cancel';
      cancelBtn.addEventListener('click', () => {
        this.dismissCurrentOverlay();
      });
      actions.append(runBtn, cancelBtn);
      panel.appendChild(actions);
    }
  }

  private updateFileBrowserButtonStates(
    spec: OverlaySpecDto,
    subMode: FileBrowserSubMode,
    isReadOnly: boolean,
  ): void {
    const confirmBtn = this.actionButtons.get('confirm');
    if (confirmBtn) confirmBtn.disabled = isReadOnly;

    if (subMode !== 'browse') return;
    const hasParent = spec.items.some((item) => item.label === '../');
    const selected = spec.items[spec.selected_index] ?? null;
    const isFileItem = Boolean(selected && selected.label !== '../' && !selected.label.endsWith('/'));
    const isEntryItem = Boolean(selected && selected.label !== '../');

    const upBtn = this.actionButtons.get('up');
    if (upBtn) upBtn.disabled = !hasParent;

    const createBtn = this.actionButtons.get('create');
    if (createBtn) createBtn.disabled = isReadOnly;

    const renameBtn = this.actionButtons.get('rename');
    if (renameBtn) renameBtn.disabled = isReadOnly || !isEntryItem;

    const deleteBtn = this.actionButtons.get('delete');
    if (deleteBtn) deleteBtn.disabled = isReadOnly || !isEntryItem;

    const splitHBtn = this.actionButtons.get('split_horizontal');
    if (splitHBtn) splitHBtn.disabled = !isFileItem;

    const splitVBtn = this.actionButtons.get('split_vertical');
    if (splitVBtn) splitVBtn.disabled = !isFileItem;
  }

  private renderListItems(
    spec: OverlaySpecDto,
    isFileBrowser: boolean,
    isPicker: boolean,
    isCommandPalette: boolean,
    isWhichKey: boolean,
    isSettings: boolean,
    fbSubMode: FileBrowserSubMode,
    isReadOnly: boolean,
  ): void {
    const listEl = this.listEl;
    if (!listEl) return;
    listEl.replaceChildren();

    if (spec.items.length === 0) {
      const empty = document.createElement('li');
      empty.className = 'touch-overlay-empty';
      empty.textContent = '(empty)';
      listEl.appendChild(empty);
      return;
    }

    spec.items.forEach((item, idx) => {
      const li = document.createElement('li');
      li.className = idx === spec.selected_index ? 'touch-overlay-item is-selected' : 'touch-overlay-item';
      li.dataset.itemIdx = String(idx);
      li.dataset.itemLabel = item.label;

      const mainBtn = document.createElement('button');
      mainBtn.type = 'button';
      mainBtn.className = 'touch-overlay-item-main';
      if (isSettings && item.id === 'save' && isReadOnly) {
        mainBtn.disabled = true;
      }

      const labelSpan = document.createElement('span');
      labelSpan.className = 'touch-overlay-item-label';
      labelSpan.textContent = item.label;
      mainBtn.appendChild(labelSpan);

      if (item.detail) {
        const detailSpan = document.createElement('span');
        detailSpan.className = 'touch-overlay-item-detail';
        detailSpan.textContent = item.detail;
        mainBtn.appendChild(detailSpan);
      }

      mainBtn.addEventListener('click', () => {
        if (isFileBrowser) {
          this.dispatchCommands([
            ['file_browser.select_index', [String(idx)]],
            ['file_browser.activate'],
          ]);
        } else if (isPicker) {
          this.dispatchCommands([
            ['picker.select_index', [String(idx)]],
            ['picker.confirm'],
          ]);
        } else if (isCommandPalette) {
          this.dispatchCommands([
            ['palette.select_index', [String(idx)]],
            ['palette.confirm'],
          ]);
        } else if (isWhichKey) {
          this.dispatchCommands([
            ['which_key.select_index', [String(idx)]],
            ['which_key.activate'],
          ]);
        } else if (isSettings) {
          if (item.id === 'save') {
            if (!isReadOnly) {
              this.dispatchCommands([
                ['settings.select_index', [String(idx)]],
                ['settings.save'],
              ]);
            }
          } else {
            this.dispatchCommands([
              ['settings.select_index', [String(idx)]],
              ['settings.activate'],
            ]);
          }
        }
      });
      li.appendChild(mainBtn);

      if (isSettings) {
        const isToggle =
          item.id === 'backdrop_blur' ||
          item.id === 'soft_wrap' ||
          item.id === 'relativenumber' ||
          item.id.startsWith('plugin.');
        const isSave = item.id === 'save';

        if (isToggle) {
          const rowActions = document.createElement('div');
          rowActions.className = 'touch-overlay-item-actions';
          const toggleBtn = document.createElement('button');
          toggleBtn.type = 'button';
          toggleBtn.className = 'touch-overlay-row-btn';
          toggleBtn.dataset.settingsToggle = item.id;
          toggleBtn.textContent = 'Toggle';
          toggleBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            this.dispatchCommands([
              ['settings.select_index', [String(idx)]],
              ['settings.activate'],
            ]);
          });
          rowActions.appendChild(toggleBtn);
          li.appendChild(rowActions);
        } else if (!isSave) {
          const rowActions = document.createElement('div');
          rowActions.className = 'touch-overlay-item-actions';

          const decBtn = document.createElement('button');
          decBtn.type = 'button';
          decBtn.className = 'touch-overlay-row-btn';
          decBtn.dataset.settingsStep = 'dec';
          decBtn.dataset.settingId = item.id;
          decBtn.textContent = '-';
          decBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            this.dispatchCommands([
              ['settings.select_index', [String(idx)]],
              ['settings.adjust', ['-1']],
            ]);
          });

          const incBtn = document.createElement('button');
          incBtn.type = 'button';
          incBtn.className = 'touch-overlay-row-btn';
          incBtn.dataset.settingsStep = 'inc';
          incBtn.dataset.settingId = item.id;
          incBtn.textContent = '+';
          incBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            this.dispatchCommands([
              ['settings.select_index', [String(idx)]],
              ['settings.adjust', ['1']],
            ]);
          });

          rowActions.append(decBtn, incBtn);
          li.appendChild(rowActions);
        }
      } else if (isFileBrowser && fbSubMode === 'browse' && item.label !== '../' && !isReadOnly) {
        const rowActions = document.createElement('div');
        rowActions.className = 'touch-overlay-item-actions';

        const renBtn = document.createElement('button');
        renBtn.type = 'button';
        renBtn.className = 'touch-overlay-row-btn';
        renBtn.dataset.rowAction = 'rename';
        renBtn.textContent = 'Ren';
        renBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          this.dispatchCommands([
            ['file_browser.select_index', [String(idx)]],
            ['file_browser.action', ['rename']],
          ]);
        });

        const delBtn = document.createElement('button');
        delBtn.type = 'button';
        delBtn.className = 'touch-overlay-row-btn';
        delBtn.dataset.rowAction = 'delete';
        delBtn.textContent = 'Del';
        delBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          this.dispatchCommands([
            ['file_browser.select_index', [String(idx)]],
            ['file_browser.action', ['delete']],
          ]);
        });

        rowActions.append(renBtn, delBtn);
        li.appendChild(rowActions);
      }

      listEl.appendChild(li);
    });
  }
}
