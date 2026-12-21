use ropey::Rope;
use slimvim_syntax::{
    HighlightSpan, InputEdit, ParseReport, SyntaxError, SyntaxLanguage, SyntaxSession,
};

/// Synchronous syntax wrapper around `slimvim_syntax::SyntaxSession`.
/// Supports step-limited incremental parses, shifted fallback trees, idle resume,
/// and viewport-bounded highlight queries.
pub struct SyntaxEngine {
    session: SyntaxSession,
    parse_complete: bool,
    last_report: Option<ParseReport>,
}

impl SyntaxEngine {
    pub fn new(language: SyntaxLanguage) -> Result<Self, SyntaxError> {
        let session = SyntaxSession::new(language)?;
        Ok(Self {
            session,
            parse_complete: false,
            last_report: None,
        })
    }

    #[must_use]
    pub const fn language(&self) -> SyntaxLanguage {
        self.session.language()
    }

    #[must_use]
    pub const fn is_parse_complete(&self) -> bool {
        self.parse_complete
    }

    #[must_use]
    pub const fn last_report(&self) -> Option<ParseReport> {
        self.last_report
    }

    #[must_use]
    pub fn has_tree(&self) -> bool {
        self.session.tree().is_some()
    }

    #[must_use]
    pub fn tree_start_byte(&self) -> Option<usize> {
        self.session
            .tree()
            .map(|tree| tree.root_node().start_byte())
    }

    pub fn parse_full(
        &mut self,
        rope: &Rope,
        max_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        let source = rope.to_string();
        let report = self.session.parse(&source, max_steps)?;
        self.parse_complete = report.completed;
        self.last_report = Some(report);
        Ok(report)
    }

    /// Shift the existing tree for one or more edits and run an incremental reparse
    /// bounded by `max_steps`.
    pub fn apply_edits_and_parse(
        &mut self,
        edits: &[InputEdit],
        rope: &Rope,
        max_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        for edit in edits {
            self.session.apply_edit(edit);
        }
        self.resume_parse(rope, max_steps)
    }

    /// Resume an incomplete parse against `rope` using the shifted fallback tree.
    pub fn resume_parse(
        &mut self,
        rope: &Rope,
        max_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        let source = rope.to_string();
        let report = self.session.reparse_incremental(&source, max_steps)?;
        self.parse_complete = report.completed;
        self.last_report = Some(report);
        Ok(report)
    }

    /// Query highlight spans strictly bounded to logical lines `[start_line, end_line_exclusive)`.
    pub fn highlight_viewport(
        &self,
        rope: &Rope,
        start_line: usize,
        end_line_exclusive: usize,
    ) -> Result<Vec<HighlightSpan>, SyntaxError> {
        let total_lines = rope.len_lines();
        let clamped_start_line = start_line.min(total_lines);
        let clamped_end_line = end_line_exclusive.min(total_lines).max(clamped_start_line);
        if clamped_start_line == clamped_end_line {
            return Ok(Vec::new());
        }
        let start_byte = rope.line_to_byte(clamped_start_line);
        let end_byte = rope.line_to_byte(clamped_end_line);
        let source = rope.to_string();
        self.session.highlight_range(&source, start_byte, end_byte)
    }
}
