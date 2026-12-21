use slimvim_syntax::{SyntaxLanguage, SyntaxSession, sample_source};
use tree_sitter::{InputEdit, Point};

#[test]
fn parses_and_highlights_all_supported_languages() {
    assert_eq!(SyntaxLanguage::ALL.len(), 11);

    for &lang in SyntaxLanguage::ALL {
        let source = sample_source(lang);
        let mut session = SyntaxSession::new(lang)
            .unwrap_or_else(|err| panic!("failed to create session for {}: {err}", lang.id()));
        let report = session
            .parse(source, None)
            .unwrap_or_else(|err| panic!("failed to parse {}: {err}", lang.id()));

        assert!(report.completed, "{} parse did not complete", lang.id());
        assert!(!report.canceled, "{} parse unexpectedly canceled", lang.id());
        assert!(report.has_tree, "{} missing syntax tree", lang.id());
        assert!(!report.root_has_error, "{} sample had syntax errors", lang.id());
        assert!(report.node_count > 1, "{} had too few nodes", lang.id());

        let spans = session
            .highlight_range(source, 0, source.len())
            .unwrap_or_else(|err| panic!("highlight query failed for {}: {err}", lang.id()));
        assert!(
            !spans.is_empty(),
            "{} produced zero highlight spans",
            lang.id()
        );
    }
}

#[test]
fn incremental_edit_updates_tree_cleanly() {
    let original = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    let edited = "fn add(a: i32, b: i32) -> i32 {\n    a * b\n}\n";
    let Some(byte_idx) = original.find('+') else {
        panic!("operator present");
    };

    let mut session = SyntaxSession::new(SyntaxLanguage::Rust)
        .unwrap_or_else(|err| panic!("rust session: {err}"));
    let first = session
        .parse(original, None)
        .unwrap_or_else(|err| panic!("initial parse: {err}"));
    assert!(first.completed);
    assert!(!first.root_has_error);

    let edit = InputEdit {
        start_byte: byte_idx,
        old_end_byte: byte_idx + 1,
        new_end_byte: byte_idx + 1,
        start_position: Point::new(1, 6),
        old_end_position: Point::new(1, 7),
        new_end_position: Point::new(1, 7),
    };
    let second = session
        .edit_and_reparse(&edit, edited, None)
        .unwrap_or_else(|err| panic!("incremental reparse: {err}"));
    assert!(second.completed);
    assert!(!second.root_has_error);
}

#[test]
fn progress_callback_cancels_mid_parse_keeps_shifted_fallback_and_reuses_parser() {
    let mut large_rust = String::new();
    for i in 0..400 {
        large_rust.push_str(&format!(
            "pub fn func_{i}(x: i32) -> i32 {{ let y = x + {i}; y * 2 }}\n"
        ));
    }

    let mut session = SyntaxSession::new(SyntaxLanguage::Rust)
        .unwrap_or_else(|err| panic!("rust session: {err}"));
    let initial = session
        .parse(&large_rust, None)
        .unwrap_or_else(|err| panic!("full initial parse: {err}"));
    assert!(initial.completed);
    assert!(initial.has_tree);

    let modified = format!("// header comment\n{large_rust}");
    let header_len = "// header comment\n".len();
    let edit = InputEdit {
        start_byte: 0,
        old_end_byte: 0,
        new_end_byte: header_len,
        start_position: Point::new(0, 0),
        old_end_position: Point::new(0, 0),
        new_end_position: Point::new(1, 0),
    };

    let canceled = session
        .edit_and_reparse(&edit, &modified, Some(1))
        .unwrap_or_else(|err| panic!("canceled incremental parse: {err}"));
    assert!(!canceled.completed, "expected parse to cancel");
    assert!(canceled.canceled, "expected canceled flag");
    assert!(
        canceled.progress_callbacks >= 1,
        "expected progress callback to fire"
    );
    assert!(
        canceled.has_tree,
        "expected shifted previous tree to remain as fallback"
    );

    let Some(fallback_tree) = session.tree() else {
        panic!("expected shifted fallback tree");
    };
    assert_eq!(fallback_tree.root_node().start_byte(), header_len);

    // Parser must remain reusable on subsequent parses without resetting state errors.
    let recovered = session
        .parse(&modified, None)
        .unwrap_or_else(|err| panic!("subsequent parse after cancel: {err}"));
    assert!(recovered.completed);
    assert!(!recovered.canceled);
    assert!(!recovered.root_has_error);
    let Some(recovered_tree) = session.tree() else {
        panic!("expected recovered tree");
    };
    assert_eq!(recovered_tree.root_node().start_byte(), 0);
}

#[test]
fn highlight_range_is_panic_safe_on_truncated_source_and_inverted_bounds() {
    let mut session = SyntaxSession::new(SyntaxLanguage::Rust)
        .unwrap_or_else(|err| panic!("rust session: {err}"));
    let report = session
        .parse("pub fn foo() { let CONST = 1; }", None)
        .unwrap_or_else(|err| panic!("rust parse: {err}"));
    assert!(report.completed);

    // Truncated source against a larger stale syntax tree triggers `#match?` predicate evaluation
    // on out-of-bounds node ranges; must not panic.
    let truncated = session
        .highlight_range("x", 0, 100)
        .unwrap_or_else(|err| panic!("highlight truncated source: {err}"));
    let _ = truncated;

    // Inverted byte bounds must clamp cleanly without error or panic.
    let inverted = session
        .highlight_range("pub fn foo() { let CONST = 1; }", 20, 5)
        .unwrap_or_else(|err| panic!("highlight inverted bounds: {err}"));
    assert!(inverted.is_empty());
}
