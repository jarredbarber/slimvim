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
        let report = self.session.parse_with_reader(
            |byte_offset, _| rope_chunk_at_byte(rope, byte_offset),
            max_steps,
        )?;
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
        let report = self.session.reparse_incremental_with_reader(
            |byte_offset, _| rope_chunk_at_byte(rope, byte_offset),
            max_steps,
        )?;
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
        self.session.highlight_range_with_provider(
            rope.len_bytes(),
            start_byte,
            end_byte,
            |range| rope_byte_slice_chunks(rope, range),
        )
    }
}

fn rope_chunk_at_byte(rope: &Rope, byte_offset: usize) -> &[u8] {
    if byte_offset >= rope.len_bytes() {
        return &[];
    }
    let Some((chunk, chunk_start_byte, _, _)) = rope.get_chunk_at_byte(byte_offset) else {
        return &[];
    };
    let Some(offset_in_chunk) = byte_offset.checked_sub(chunk_start_byte) else {
        return &[];
    };
    chunk.as_bytes().get(offset_in_chunk..).unwrap_or(&[])
}

fn rope_byte_slice_chunks(
    rope: &Rope,
    range: core::ops::Range<usize>,
) -> impl Iterator<Item = &str> {
    rope.get_byte_slice(range)
        .map(|slice| slice.chunks())
        .into_iter()
        .flatten()
}
