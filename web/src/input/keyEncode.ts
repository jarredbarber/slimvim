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

export function encodeKeyboardEventToIntent(ev: {
  key: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  isComposing?: boolean;
}): EditIntentKeyChordJson | null {
  if (ev.isComposing) {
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
