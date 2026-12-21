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

/// Vim register storage supporting unnamed `""`, yank `"0`, and named `"a.."z` registers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterStore {
    unnamed: Option<RegisterEntry>,
    yank_zero: Option<RegisterEntry>,
    named: BTreeMap<char, RegisterEntry>,
}

impl RegisterStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_valid_register(ch: char) -> bool {
        matches!(ch, '"' | '0' | '_' | 'a'..='z' | 'A'..='Z')
    }

    pub fn set_yank(&mut self, register: Option<char>, text: String, kind: RegisterKind) {
        if register == Some('_') {
            return;
        }
        let entry = RegisterEntry { text, kind };
        match register {
            None | Some('"') => {
                self.yank_zero = Some(entry.clone());
                self.unnamed = Some(entry);
            }
            Some('0') => {
                self.yank_zero = Some(entry.clone());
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

    pub fn set_delete(&mut self, register: Option<char>, text: String, kind: RegisterKind) {
        if register == Some('_') {
            return;
        }
        let entry = RegisterEntry { text, kind };
        match register {
            None | Some('"') | Some('0') => {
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

    #[must_use]
    pub fn get(&self, register: Option<char>) -> Option<&RegisterEntry> {
        match register {
            None | Some('"') => self.unnamed.as_ref(),
            Some('0') => self.yank_zero.as_ref(),
            Some(c) if c.is_ascii_alphabetic() => self.named.get(&c.to_ascii_lowercase()),
            Some('_') | Some(_) => None,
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
