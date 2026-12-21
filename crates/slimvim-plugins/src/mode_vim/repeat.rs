use crate::mode_vim::{Motion, Operator, TextObject};

/// How an Insert session was initiated so `.` can repeat it accurately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertEntryKind {
    Insert,
    InsertFirstNonBlank,
    Append,
    AppendEnd,
    OpenBelow,
    OpenAbove,
    ChangeMotion { motion: Motion, count: usize },
    ChangeTextObj { obj: TextObject, count: usize },
    ChangeLines { count: usize },
    ChangeVisual {
        linewise: bool,
        char_len: usize,
        line_count: usize,
    },
}

/// Active Insert or Replace session being recorded until `<Esc>` returns to Normal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveInsertSession {
    pub is_replace: bool,
    pub entry: InsertEntryKind,
    pub initial_count: usize,
    pub typed: String,
    /// Overwritten characters (`Some(old_char)` = replaced char, `None` = inserted/appended).
    pub replace_stack: Vec<Option<char>>,
}

impl ActiveInsertSession {
    #[must_use]
    pub const fn new(is_replace: bool, entry: InsertEntryKind, initial_count: usize) -> Self {
        Self {
            is_replace,
            entry,
            initial_count,
            typed: String::new(),
            replace_stack: Vec::new(),
        }
    }

    pub fn push_insert_char(&mut self, ch: char) {
        self.typed.push(ch);
    }

    pub fn push_insert_str(&mut self, s: &str) {
        self.typed.push_str(s);
    }

    pub fn pop_insert_char(&mut self) {
        self.typed.pop();
    }

    pub fn push_replace_char(&mut self, ch: char, overwritten: Option<char>) {
        self.typed.push(ch);
        self.replace_stack.push(overwritten);
    }

    pub fn push_replace_batch(&mut self, s: &str, overwritten: Vec<Option<char>>) {
        self.typed.push_str(s);
        self.replace_stack.extend(overwritten);
    }

    pub fn pop_replace_step(&mut self) -> Option<Option<char>> {
        let prev = self.replace_stack.pop()?;
        self.typed.pop();
        Some(prev)
    }

    pub fn reset_on_cursor_move(&mut self) {
        self.entry = InsertEntryKind::Insert;
        self.initial_count = 1;
        self.typed.clear();
        self.replace_stack.clear();
    }
}

/// Visual Block non-insert operation recorded for dot-repeat (`.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualBlockOp {
    Delete { register: Option<char> },
    Replace { ch: char },
    ToggleCase,
    Lowercase,
    Uppercase,
    Indent { count: usize },
    Outdent { count: usize },
}

/// Visual Block insert/change variant recorded for dot-repeat (`.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockInsertKind {
    Insert,
    Append,
    Change { register: Option<char> },
}

/// Last repeatable Normal/Visual/Insert/Replace edit for `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatableEdit {
    Insert {
        entry: InsertEntryKind,
        count: usize,
        text: String,
    },
    Replace {
        count: usize,
        text: String,
    },
    OperatorMotion {
        op: Operator,
        motion: Motion,
        count: usize,
        register: Option<char>,
    },
    OperatorTextObj {
        op: Operator,
        obj: TextObject,
        count: usize,
        register: Option<char>,
    },
    OperatorLinewise {
        op: Operator,
        count: usize,
        register: Option<char>,
    },
    VisualOperator {
        op: Operator,
        linewise: bool,
        char_len: usize,
        line_count: usize,
        indent_levels: usize,
        register: Option<char>,
    },
    DeleteChars {
        count: usize,
        register: Option<char>,
    },
    Put {
        after: bool,
        count: usize,
        register: Option<char>,
    },
    ReplaceChar {
        count: usize,
        ch: char,
    },
    Join {
        count: usize,
        raw: bool,
    },
    ToggleCharCase {
        count: usize,
    },
    AdjustNumber {
        increment: bool,
        count: usize,
    },
    VisualBlock {
        op: VisualBlockOp,
        line_count: usize,
        col_count: usize,
        dollar: bool,
    },
    VisualBlockInsert {
        kind: BlockInsertKind,
        line_count: usize,
        col_count: usize,
        dollar: bool,
        text: String,
    },
}

/// Dot-repeat tracker owned by `ModeVimPlugin`.
#[derive(Debug, Default, Clone)]
pub struct RepeatState {
    pub active_session: Option<ActiveInsertSession>,
    pub last_edit: Option<RepeatableEdit>,
}

impl RepeatState {
    pub fn begin_session(
        &mut self,
        is_replace: bool,
        entry: InsertEntryKind,
        initial_count: usize,
    ) {
        self.active_session = Some(ActiveInsertSession::new(
            is_replace,
            entry,
            initial_count.max(1),
        ));
    }

    pub fn take_session(&mut self) -> Option<ActiveInsertSession> {
        self.active_session.take()
    }

    pub fn clear_session(&mut self) {
        self.active_session = None;
    }

    pub fn record(&mut self, edit: RepeatableEdit) {
        self.last_edit = Some(edit);
    }

    #[must_use]
    pub const fn last_edit(&self) -> Option<&RepeatableEdit> {
        self.last_edit.as_ref()
    }
}
