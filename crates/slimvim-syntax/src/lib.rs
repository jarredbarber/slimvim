#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use core::fmt;
use core::ops::ControlFlow;
use std::borrow::Cow;
pub use tree_sitter::{InputEdit, Point};
use tree_sitter::{Language, Node, ParseOptions, Parser, Query, QueryCursor, StreamingIterator, Tree};

/// All language variants covered by the v1 7-family static Tree-sitter grammar set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxLanguage {
    Markdown,
    MarkdownInline,
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Lua,
    Python,
    Json,
    Toml,
    Bash,
}

impl SyntaxLanguage {
    pub const ALL: &'static [SyntaxLanguage] = &[
        SyntaxLanguage::Markdown,
        SyntaxLanguage::MarkdownInline,
        SyntaxLanguage::Rust,
        SyntaxLanguage::TypeScript,
        SyntaxLanguage::Tsx,
        SyntaxLanguage::JavaScript,
        SyntaxLanguage::Lua,
        SyntaxLanguage::Python,
        SyntaxLanguage::Json,
        SyntaxLanguage::Toml,
        SyntaxLanguage::Bash,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::MarkdownInline => "markdown_inline",
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Lua => "lua",
            Self::Python => "python",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Bash => "bash",
        }
    }

    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|lang| lang.id() == id)
    }

    #[must_use]
    pub fn tree_sitter_language(self) -> Option<Language> {
        match self {
            #[cfg(feature = "all-grammars")]
            Self::Markdown => Some(tree_sitter_md::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::MarkdownInline => Some(tree_sitter_md::INLINE_LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            #[cfg(feature = "all-grammars")]
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            #[cfg(feature = "all-grammars")]
            Self::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Lua => Some(tree_sitter_lua::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Json => Some(tree_sitter_json::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Toml => Some(tree_sitter_toml_ng::LANGUAGE.into()),
            #[cfg(feature = "all-grammars")]
            Self::Bash => Some(tree_sitter_bash::LANGUAGE.into()),
            #[cfg(not(feature = "all-grammars"))]
            _ => None,
        }
    }

    #[must_use]
    pub fn highlights_query(self) -> Cow<'static, str> {
        match self {
            #[cfg(feature = "all-grammars")]
            Self::Markdown => Cow::Borrowed(tree_sitter_md::HIGHLIGHT_QUERY_BLOCK),
            #[cfg(feature = "all-grammars")]
            Self::MarkdownInline => Cow::Borrowed(tree_sitter_md::HIGHLIGHT_QUERY_INLINE),
            #[cfg(feature = "all-grammars")]
            Self::Rust => Cow::Borrowed(tree_sitter_rust::HIGHLIGHTS_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::TypeScript => Cow::Owned(format!(
                "{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY
            )),
            #[cfg(feature = "all-grammars")]
            Self::Tsx => Cow::Owned(format!(
                "{}\n{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY
            )),
            #[cfg(feature = "all-grammars")]
            Self::JavaScript => Cow::Borrowed(tree_sitter_javascript::HIGHLIGHT_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::Lua => Cow::Borrowed(tree_sitter_lua::HIGHLIGHTS_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::Python => Cow::Borrowed(tree_sitter_python::HIGHLIGHTS_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::Json => Cow::Borrowed(tree_sitter_json::HIGHLIGHTS_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::Toml => Cow::Borrowed(tree_sitter_toml_ng::HIGHLIGHTS_QUERY),
            #[cfg(feature = "all-grammars")]
            Self::Bash => Cow::Borrowed(tree_sitter_bash::HIGHLIGHT_QUERY),
            #[cfg(not(feature = "all-grammars"))]
            _ => Cow::Borrowed(""),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxError {
    UnsupportedLanguage(SyntaxLanguage),
    LanguageSetup(String),
    QueryCompile(String),
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedLanguage(lang) => write!(f, "unsupported language: {}", lang.id()),
            Self::LanguageSetup(msg) => write!(f, "language setup failed: {msg}"),
            Self::QueryCompile(msg) => write!(f, "query compile failed: {msg}"),
        }
    }
}

impl std::error::Error for SyntaxError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub capture_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseReport {
    pub completed: bool,
    pub canceled: bool,
    pub progress_callbacks: usize,
    pub has_tree: bool,
    pub root_has_error: bool,
    pub node_count: usize,
}

pub struct SyntaxSession {
    language: SyntaxLanguage,
    parser: Parser,
    highlight_query: Query,
    tree: Option<Tree>,
}

impl SyntaxSession {
    pub fn new(language: SyntaxLanguage) -> Result<Self, SyntaxError> {
        let ts_language = language
            .tree_sitter_language()
            .ok_or(SyntaxError::UnsupportedLanguage(language))?;

        let mut parser = Parser::new();
        parser
            .set_language(&ts_language)
            .map_err(|err| SyntaxError::LanguageSetup(err.to_string()))?;

        let highlight_query = Query::new(&ts_language, language.highlights_query().as_ref())
            .map_err(|err| SyntaxError::QueryCompile(err.to_string()))?;

        Ok(Self {
            language,
            parser,
            highlight_query,
            tree: None,
        })
    }

    #[must_use]
    pub const fn language(&self) -> SyntaxLanguage {
        self.language
    }

    #[must_use]
    pub const fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    pub fn parse(
        &mut self,
        source: &str,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        let bytes = source.as_bytes();
        self.parse_with_reader(
            |byte_offset, _position| bytes.get(byte_offset..).unwrap_or(&[]),
            max_progress_steps,
        )
    }

    pub fn parse_with_reader<T, F>(
        &mut self,
        read_chunk: F,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError>
    where
        T: AsRef<[u8]>,
        F: FnMut(usize, Point) -> T,
    {
        self.run_parse(read_chunk, None, max_progress_steps)
    }

    pub fn apply_edit(&mut self, edit: &InputEdit) {
        if let Some(prev) = self.tree.as_mut() {
            prev.edit(edit);
        }
    }

    pub fn reparse_incremental(
        &mut self,
        new_source: &str,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        let bytes = new_source.as_bytes();
        self.reparse_incremental_with_reader(
            |byte_offset, _position| bytes.get(byte_offset..).unwrap_or(&[]),
            max_progress_steps,
        )
    }

    pub fn reparse_incremental_with_reader<T, F>(
        &mut self,
        read_chunk: F,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError>
    where
        T: AsRef<[u8]>,
        F: FnMut(usize, Point) -> T,
    {
        let prev_clone = self.tree.clone();
        self.run_parse(read_chunk, prev_clone.as_ref(), max_progress_steps)
    }

    pub fn edit_and_reparse(
        &mut self,
        edit: &InputEdit,
        new_source: &str,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError> {
        self.apply_edit(edit);
        self.reparse_incremental(new_source, max_progress_steps)
    }

    fn run_parse<T, F>(
        &mut self,
        mut read_chunk: F,
        old_tree: Option<&Tree>,
        max_progress_steps: Option<usize>,
    ) -> Result<ParseReport, SyntaxError>
    where
        T: AsRef<[u8]>,
        F: FnMut(usize, Point) -> T,
    {
        let mut progress_callbacks = 0usize;
        let mut callback = |_state: &tree_sitter::ParseState| -> ControlFlow<()> {
            progress_callbacks = progress_callbacks.saturating_add(1);
            match max_progress_steps {
                Some(limit) if progress_callbacks >= limit => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            }
        };

        let options = ParseOptions::new().progress_callback(&mut callback);
        let parsed = self
            .parser
            .parse_with_options(&mut read_chunk, old_tree, Some(options));

        let completed = parsed.is_some();
        if let Some(new_tree) = parsed {
            self.tree = Some(new_tree);
        }

        let (has_tree, root_has_error, node_count) = match self.tree.as_ref() {
            Some(tree) => {
                let root = tree.root_node();
                (true, root.has_error(), count_nodes(root))
            }
            None => (false, false, 0),
        };

        Ok(ParseReport {
            completed,
            canceled: !completed,
            progress_callbacks,
            has_tree,
            root_has_error,
            node_count,
        })
    }

    pub fn highlight_range(
        &self,
        source: &str,
        start_byte: usize,
        end_byte: usize,
    ) -> Result<Vec<HighlightSpan>, SyntaxError> {
        let bytes = source.as_bytes();
        self.highlight_range_with_provider(bytes.len(), start_byte, end_byte, |range| {
            core::iter::once(bytes.get(range).unwrap_or(&[]))
        })
    }

    pub fn highlight_range_with_provider<F, Iter, Item>(
        &self,
        total_bytes: usize,
        start_byte: usize,
        end_byte: usize,
        mut slice_provider: F,
    ) -> Result<Vec<HighlightSpan>, SyntaxError>
    where
        F: FnMut(core::ops::Range<usize>) -> Iter,
        Iter: Iterator<Item = Item>,
        Item: AsRef<[u8]>,
    {
        let Some(tree) = self.tree.as_ref() else {
            return Ok(Vec::new());
        };
        let clamped_start = start_byte.min(total_bytes);
        let clamped_end = end_byte.min(total_bytes).max(clamped_start);
        if clamped_start == clamped_end {
            return Ok(Vec::new());
        }

        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(clamped_start..clamped_end);
        let capture_names = self.highlight_query.capture_names();
        let mut matches =
            cursor.matches(&self.highlight_query, tree.root_node(), |node: Node<'_>| {
                slice_provider(node.byte_range())
            });
        let mut spans = Vec::new();
        while let Some(m) = matches.next() {
            for capture in m.captures() {
                let capture_name = capture_names
                    .get(capture.index as usize)
                    .copied()
                    .unwrap_or("unknown");
                spans.push(HighlightSpan {
                    start_byte: capture.node.start_byte(),
                    end_byte: capture.node.end_byte(),
                    capture_name: capture_name.to_owned(),
                });
            }
        }
        Ok(spans)
    }
}

fn count_nodes(root: Node<'_>) -> usize {
    let mut count = 0usize;
    let mut cursor = root.walk();
    loop {
        count = count.saturating_add(1);
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return count;
            }
        }
    }
}

#[must_use]
pub fn sample_source(language: SyntaxLanguage) -> &'static str {
    match language {
        SyntaxLanguage::Markdown => "# Heading\n\n- item one\n\n```rust\nlet x = 1;\n```\n",
        SyntaxLanguage::MarkdownInline => {
            "Hello **world** with `inline_code` and [link](https://example.com)."
        }
        SyntaxLanguage::Rust => {
            "pub fn add(a: i32, b: i32) -> i32 {\n    let sum = a + b;\n    sum\n}\n"
        }
        SyntaxLanguage::TypeScript => {
            "export function greet(name: string): string {\n  return `Hello, ${name}`;\n}\n"
        }
        SyntaxLanguage::Tsx => {
            "export const Badge = ({ label }: { label: string }) => <span className=\"badge\">{label}</span>;\n"
        }
        SyntaxLanguage::JavaScript => "export function mul(a, b) {\n  return a * b;\n}\n",
        SyntaxLanguage::Lua => {
            "local function fib(n)\n  if n < 2 then return n end\n  return fib(n - 1) + fib(n - 2)\nend\n"
        }
        SyntaxLanguage::Python => "def greet(name: str) -> str:\n    return f\"hi {name}\"\n",
        SyntaxLanguage::Json => "{\n  \"name\": \"slimvim\",\n  \"version\": 1,\n  \"ok\": true\n}\n",
        SyntaxLanguage::Toml => "[package]\nname = \"slimvim\"\nedition = \"2024\"\n",
        SyntaxLanguage::Bash => "#!/usr/bin/env bash\nset -euo pipefail\necho \"hello $USER\"\n",
    }
}
