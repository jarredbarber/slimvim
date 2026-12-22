export type KeyCodeJson =
  | { Char: string }
  | 'Enter'
  | 'Tab'
  | 'Backspace'
  | 'Delete'
  | 'Escape'
  | 'Up'
  | 'Down'
  | 'Left'
  | 'Right'
  | 'Home'
  | 'End'
  | 'PageUp'
  | 'PageDown'
  | { F: number };

export interface EditIntentKeyChordJson {
  KeyChord: {
    key: KeyCodeJson;
    modifiers: {
      ctrl: boolean;
      alt: boolean;
      shift: boolean;
      meta: boolean;
    };
  };
}

export interface EditIntentTextInsertJson {
  Text: {
    Insert: {
      text: string;
    };
  };
}

export function encodeKeyboardEventToIntent(ev: {
  key: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  isComposing?: boolean;
}): EditIntentKeyChordJson | null {
  if (ev.isComposing || ev.key === 'Dead' || ev.key === 'Process') {
    return null;
  }

  let keyCode: KeyCodeJson | null = null;
  switch (ev.key) {
    case 'Enter':
      keyCode = 'Enter';
      break;
    case 'Tab':
      keyCode = 'Tab';
      break;
    case 'Backspace':
      keyCode = 'Backspace';
      break;
    case 'Delete':
      keyCode = 'Delete';
      break;
    case 'Escape':
      keyCode = 'Escape';
      break;
    case 'ArrowUp':
      keyCode = 'Up';
      break;
    case 'ArrowDown':
      keyCode = 'Down';
      break;
    case 'ArrowLeft':
      keyCode = 'Left';
      break;
    case 'ArrowRight':
      keyCode = 'Right';
      break;
    case 'Home':
      keyCode = 'Home';
      break;
    case 'End':
      keyCode = 'End';
      break;
    case 'PageUp':
      keyCode = 'PageUp';
      break;
    case 'PageDown':
      keyCode = 'PageDown';
      break;
    default: {
      if (ev.key.startsWith('F') && ev.key.length >= 2 && ev.key.length <= 3) {
        const num = Number.parseInt(ev.key.slice(1), 10);
        if (Number.isInteger(num) && num >= 1 && num <= 24) {
          keyCode = { F: num };
          break;
        }
      }
      if ([...ev.key].length === 1) {
        keyCode = { Char: ev.key };
      }
      break;
    }
  }

  if (!keyCode) {
    return null;
  }

  return {
    KeyChord: {
      key: keyCode,
      modifiers: {
        ctrl: ev.ctrlKey,
        alt: ev.altKey,
        shift: ev.shiftKey,
        meta: ev.metaKey,
      },
    },
  };
}

export interface KeyboardControllerOptions {
  target: HTMLElement;
  onKeyChord: (intent: EditIntentKeyChordJson, nowMs: number) => void;
  onTextCommit: (intent: EditIntentTextInsertJson, nowMs: number) => void;
  onSave?: () => void;
  onCommandPalette?: () => void;
  onCopy?: () => string | null;
  onPasteText?: (text: string, nowMs: number) => void;
}

/**
 * Routes physical keyboard chords, dead-key/IME `compositionend` commits,
 * and clipboard copy/paste shortcuts into `SlimVimEditor`.
 */
export class KeyboardController {
  private readonly target: HTMLElement;
  private readonly options: KeyboardControllerOptions;
  private disposed = false;

  constructor(options: KeyboardControllerOptions) {
    this.target = options.target;
    this.options = options;

    this.target.addEventListener('keydown', this.handleKeyDown);
    this.target.addEventListener('compositionend', this.handleCompositionEnd);
    this.target.addEventListener('paste', this.handlePaste);
  }

  private handleKeyDown = (ev: KeyboardEvent): void => {
    if (this.disposed) return;

    const lower = ev.key.toLowerCase();
    if (
      (ev.ctrlKey || ev.metaKey) &&
      !ev.altKey &&
      lower === 'k' &&
      this.options.onCommandPalette
    ) {
      ev.preventDefault();
      ev.stopPropagation();
      this.options.onCommandPalette();
      return;
    }

    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && lower === 's' && this.options.onSave) {
      ev.preventDefault();
      this.options.onSave();
      return;
    }

    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && lower === 'c' && this.options.onCopy) {
      const copied = this.options.onCopy();
      if (copied !== null && copied.length > 0) {
        ev.preventDefault();
        void navigator.clipboard?.writeText?.(copied).catch(() => {});
        return;
      }
    }

    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && lower === 'v' && this.options.onPasteText) {
      // Allow Ctrl+Shift+V or Cmd+V clipboard paste when navigator.clipboard is available
      if (ev.shiftKey || ev.metaKey) {
        ev.preventDefault();
        const nowMs = ev.timeStamp || performance.now();
        void navigator.clipboard
          ?.readText?.()
          .then((text) => {
            if (text && !this.disposed) {
              this.options.onPasteText?.(text, nowMs);
            }
          })
          .catch(() => {});
        return;
      }
    }

    const intent = encodeKeyboardEventToIntent(ev);
    if (!intent) return;
    ev.preventDefault();
    this.options.onKeyChord(intent, ev.timeStamp || performance.now());
  };

  private handleCompositionEnd = (ev: CompositionEvent): void => {
    if (this.disposed || !ev.data) return;
    this.options.onTextCommit(
      { Text: { Insert: { text: ev.data } } },
      ev.timeStamp || performance.now(),
    );
  };

  private handlePaste = (ev: ClipboardEvent): void => {
    if (this.disposed || !this.options.onPasteText) return;
    const text = ev.clipboardData?.getData('text/plain');
    if (text) {
      ev.preventDefault();
      this.options.onPasteText(text, ev.timeStamp || performance.now());
    }
  };

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.target.removeEventListener('keydown', this.handleKeyDown);
    this.target.removeEventListener('compositionend', this.handleCompositionEnd);
    this.target.removeEventListener('paste', this.handlePaste);
  }
}
