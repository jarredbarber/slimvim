#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_syntax::{InputEdit, Point, SyntaxLanguage, SyntaxSession, sample_source};
use std::time::Instant;

fn generate_large_rust(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 64);
    for i in 0..lines {
        out.push_str(&format!(
            "pub fn func_{i}(x: i32) -> i32 {{ let y = x + {i}; y * 2 }}\n"
        ));
    }
    out
}

fn main() {
    println!("=== Native Sample Parse + Highlight ===");
    for &lang in SyntaxLanguage::ALL {
        let src = sample_source(lang);
        let t_init = Instant::now();
        let mut session = match SyntaxSession::new(lang) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("{}: session init failed: {err}", lang.id());
                std::process::exit(1);
            }
        };
        let init_us = t_init.elapsed().as_secs_f64() * 1000.0;

        let t_parse = Instant::now();
        let report = match session.parse(src, None) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("{}: parse failed: {err}", lang.id());
                std::process::exit(1);
            }
        };
        let parse_ms = t_parse.elapsed().as_secs_f64() * 1000.0;

        let t_hl = Instant::now();
        let spans = match session.highlight_range(src, 0, src.len()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("{}: highlight failed: {err}", lang.id());
                std::process::exit(1);
            }
        };
        let hl_ms = t_hl.elapsed().as_secs_f64() * 1000.0;

        println!(
            "{:<16} bytes={:<4} nodes={:<3} spans={:<3} init_ms={:.3} parse_ms={:.3} hl_ms={:.3}",
            lang.id(),
            src.len(),
            report.node_count,
            spans.len(),
            init_us,
            parse_ms,
            hl_ms
        );
    }

    for count in [400usize, 2000usize] {
        let src = generate_large_rust(count);
        let mut session = match SyntaxSession::new(SyntaxLanguage::Rust) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("rust session init failed: {err}");
                std::process::exit(1);
            }
        };

        let t0 = Instant::now();
        let cold = match session.parse(&src, None) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("cold parse failed: {err}");
                std::process::exit(1);
            }
        };
        let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let header = "// header comment\n";
        let modified = format!("{header}{src}");
        let edit = InputEdit {
            start_byte: 0,
            old_end_byte: 0,
            new_end_byte: header.len(),
            start_position: Point::new(0, 0),
            old_end_position: Point::new(0, 0),
            new_end_position: Point::new(1, 0),
        };

        let t1 = Instant::now();
        let inc = match session.edit_and_reparse(&edit, &modified, None) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("incremental parse failed: {err}");
                std::process::exit(1);
            }
        };
        let inc_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let modified2 = format!("{header}{modified}");
        let edit2 = InputEdit {
            start_byte: 0,
            old_end_byte: 0,
            new_end_byte: header.len(),
            start_position: Point::new(0, 0),
            old_end_position: Point::new(0, 0),
            new_end_position: Point::new(1, 0),
        };

        let t2 = Instant::now();
        let canceled = match session.edit_and_reparse(&edit2, &modified2, Some(1)) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("canceled parse failed: {err}");
                std::process::exit(1);
            }
        };
        let cancel_ms = t2.elapsed().as_secs_f64() * 1000.0;

        println!(
            "rust_{count} bytes={} cold_ms={:.3} (nodes={}) inc_ms={:.3} (nodes={}) cancel_ms={:.3} (canceled={}, callbacks={})",
            src.len(),
            cold_ms,
            cold.node_count,
            inc_ms,
            inc.node_count,
            cancel_ms,
            canceled.canceled,
            canceled.progress_callbacks
        );
    }
}
