use std::collections::BTreeMap;

/// Shape of text stored in a Vim register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterKind {
    Charwise,
    Linewise,
    Blockwise,
}

/// Content and shape of a single Vim register slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterEntry {
    pub text: String,
    pub kind: RegisterKind,
}

/// Vim register storage supporting unnamed `""`, yank `"0`, numbered `"1.."9`,
/// named `"a.."z`, black-hole `"_`, clipboard `"+`/`"*`, read-only `".`/`"%`/`":`/`"/`,
/// and expression `"=` registers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterStore {
    unnamed: Option<RegisterEntry>,
    yank_zero: Option<RegisterEntry>,
    numbered: [Option<RegisterEntry>; 9],
    named: BTreeMap<char, RegisterEntry>,
    clipboard: Option<RegisterEntry>,
    last_insert: Option<RegisterEntry>,
    last_command: Option<RegisterEntry>,
    last_search: Option<RegisterEntry>,
    expression: Option<RegisterEntry>,
}

impl RegisterStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_valid_register(ch: char) -> bool {
        matches!(
            ch,
            '"' | '0'..='9'
                | '_'
                | 'a'..='z'
                | 'A'..='Z'
                | '+'
                | '*'
                | '.'
                | '%'
                | ':'
                | '/'
                | '='
        )
    }

    #[must_use]
    pub const fn is_read_only_register(ch: char) -> bool {
        matches!(ch, '.' | '%' | ':' | '/' | '=')
    }

    pub fn set_yank(&mut self, register: Option<char>, text: String, kind: RegisterKind) {
        self.write_register(register, text, kind, true);
    }

    pub fn set_delete(&mut self, register: Option<char>, text: String, kind: RegisterKind) {
        self.write_register(register, text, kind, false);
    }

    fn write_register(
        &mut self,
        register: Option<char>,
        text: String,
        kind: RegisterKind,
        is_yank: bool,
    ) {
        if register == Some('_') || register.is_some_and(Self::is_read_only_register) {
            return;
        }
        let entry = RegisterEntry { text, kind };
        match register {
            None | Some('"') | Some('0') => {
                if is_yank {
                    self.yank_zero = Some(entry.clone());
                } else if entry.kind == RegisterKind::Linewise || entry.text.contains('\n') {
                    self.push_numbered_delete(entry.clone());
                }
                self.unnamed = Some(entry);
            }
            Some('+' | '*') => {
                self.clipboard = Some(entry.clone());
                self.unnamed = Some(entry);
            }
            Some(c) if c.is_ascii_lowercase() => {
                self.named.insert(c, entry.clone());
                self.unnamed = Some(entry);
            }
            Some(c) if c.is_ascii_uppercase() => {
                let lower = c.to_ascii_lowercase();
                let combined = append_register_entry(self.named.get(&lower), entry);
                self.named.insert(lower, combined.clone());
                self.unnamed = Some(combined);
            }
            Some(_) => {}
        }
    }

    pub fn set_last_insert(&mut self, text: String) {
        self.last_insert = Some(RegisterEntry {
            text,
            kind: RegisterKind::Charwise,
        });
    }

    pub fn set_last_command(&mut self, cmd: String) {
        self.last_command = Some(RegisterEntry {
            text: cmd,
            kind: RegisterKind::Charwise,
        });
    }

    pub fn set_last_search(&mut self, pattern: String) {
        self.last_search = Some(RegisterEntry {
            text: pattern,
            kind: RegisterKind::Charwise,
        });
    }

    pub fn set_expression(&mut self, text: String) {
        self.expression = Some(RegisterEntry {
            text,
            kind: RegisterKind::Charwise,
        });
    }

    #[must_use]
    pub fn get(&self, register: Option<char>) -> Option<&RegisterEntry> {
        match register {
            None | Some('"') => self.unnamed.as_ref(),
            Some('0') => self.yank_zero.as_ref(),
            Some(c @ '1'..='9') => self
                .numbered
                .get((c as usize).saturating_sub('1' as usize))
                .and_then(Option::as_ref),
            Some(c) if c.is_ascii_alphabetic() => self.named.get(&c.to_ascii_lowercase()),
            Some('+' | '*') => self.clipboard.as_ref(),
            Some('.') => self.last_insert.as_ref(),
            Some(':') => self.last_command.as_ref(),
            Some('/') => self.last_search.as_ref(),
            Some('=') => self.expression.as_ref(),
            Some('%' | '_') | Some(_) => None,
        }
    }

    fn push_numbered_delete(&mut self, entry: RegisterEntry) {
        self.numbered.rotate_right(1);
        if let Some(first) = self.numbered.first_mut() {
            *first = Some(entry);
        }
    }
}

fn append_register_entry(existing: Option<&RegisterEntry>, next: RegisterEntry) -> RegisterEntry {
    let Some(prev) = existing else {
        return next;
    };
    let kind = if prev.kind == RegisterKind::Linewise || next.kind == RegisterKind::Linewise {
        RegisterKind::Linewise
    } else if prev.kind == RegisterKind::Blockwise && next.kind == RegisterKind::Blockwise {
        RegisterKind::Blockwise
    } else if prev.kind == RegisterKind::Blockwise || next.kind == RegisterKind::Blockwise {
        RegisterKind::Linewise
    } else {
        RegisterKind::Charwise
    };
    let mut text = prev.text.clone();
    if kind != RegisterKind::Charwise && !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&next.text);
    RegisterEntry { text, kind }
}
