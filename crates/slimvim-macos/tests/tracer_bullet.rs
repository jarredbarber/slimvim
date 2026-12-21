#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::sync::Arc;

use slimvim_core::{EditIntent, KeyChord, KeyCode, KeyModifiers, Selection, TextIntent};
use slimvim_daemon::{AppState, DaemonConfig, WS_ROUTE, build_router};
use slimvim_macos::cli::{CliError, LaunchMode, parse_args_from};
use slimvim_macos::clipboard::{
    ClipboardAdapter, ClipboardBackend, MemoryClipboard, SystemClipboard,
};
use slimvim_macos::fonts::load_fonts;
use slimvim_macos::input::{
    ime_to_intent, map_key_to_chord, mouse_to_intent, mouse_wheel_to_lines,
};
use slimvim_macos::renderer::{OffscreenTargetError, WgpuRenderer};
use slimvim_macos::session::{EditorSession, SaveOutcome};
use slimvim_plugins::infer_language_id;
use slimvim_protocol::{ConfigFile, RgbaColor, ThemeTokens, Uri};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::RenderFrame;
use slimvim_render::primitives::{PrimitiveMetrics, UnderlineStyle, emit_underline};
use slimvim_system::{LocalSystem, SystemClient, SystemProvider};
use tempfile::tempdir;
use tokio::net::TcpListener;
use winit::event::{ElementState, Ime, MouseScrollDelta};
use winit::keyboard::{Key, ModifiersState, NamedKey};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn some_or_err<T>(opt: Option<T>, msg: &str) -> Result<T, Box<dyn std::error::Error>> {
    opt.ok_or_else(|| std::io::Error::other(msg).into())
}

#[test]
fn cli_parses_local_and_remote_modes() -> TestResult {
    let scratch = parse_args_from(["slimvim"])?;
    assert_eq!(scratch.file, None);
    assert_eq!(scratch.remote, None);
    let target = scratch.resolve_launch_target()?;
    assert_eq!(target.initial_uri.as_str(), "mem://scratch");
    assert!(matches!(target.mode, LaunchMode::Local { .. }));

    let local_file = parse_args_from(["slimvim", "Cargo.toml"])?;
    assert_eq!(local_file.file.as_deref(), Some("Cargo.toml"));
    let target = local_file.resolve_launch_target()?;
    assert!(target.initial_uri.is_file());
    assert!(matches!(target.mode, LaunchMode::Local { .. }));

    let remote = parse_args_from(["slimvim", "--remote", "ws://127.0.0.1:8086/ws", "src/main.rs"])?;
    assert_eq!(remote.remote.as_deref(), Some("ws://127.0.0.1:8086/ws"));
    assert_eq!(remote.file.as_deref(), Some("src/main.rs"));
    let target = remote.resolve_launch_target()?;
    assert!(matches!(
        target.mode,
        LaunchMode::Remote { ref ws_url } if ws_url == "ws://127.0.0.1:8086/ws"
    ));
    Ok(())
}

#[test]
fn input_translates_keys_modifiers_and_ime_to_intents() -> TestResult {
    let chord = some_or_err(
        map_key_to_chord(
            &Key::Character("i".into()),
            &Key::Character("i".into()),
            ElementState::Pressed,
            ModifiersState::empty(),
        ),
        "plain 'i' should map",
    )?;
    assert_eq!(chord.key, KeyCode::Char('i'));
    assert_eq!(chord.modifiers, KeyModifiers::default());

    let released = map_key_to_chord(
        &Key::Character("i".into()),
        &Key::Character("i".into()),
        ElementState::Released,
        ModifiersState::empty(),
    );
    assert!(released.is_none());

    // Simulate macOS Option/Ctrl producing altered logical_key while key_without_modifiers holds 's'
    let cmd_s = some_or_err(
        map_key_to_chord(
            &Key::Character("ß".into()),
            &Key::Character("s".into()),
            ElementState::Pressed,
            ModifiersState::SUPER,
        ),
        "Cmd+S should map",
    )?;
    assert_eq!(cmd_s.key, KeyCode::Char('s'));
    assert!(cmd_s.modifiers.meta);
    assert!(!cmd_s.modifiers.ctrl);

    let esc = some_or_err(
        map_key_to_chord(
            &Key::Named(NamedKey::Escape),
            &Key::Named(NamedKey::Escape),
            ElementState::Pressed,
            ModifiersState::empty(),
        ),
        "Escape should map",
    )?;
    assert_eq!(esc.key, KeyCode::Escape);

    let ime_commit = ime_to_intent(&Ime::Commit("hello 世界".to_owned()), Some((2, 5)));
    assert_eq!(
        ime_commit,
        Some(EditIntent::Text(TextIntent::CompositionCommit {
            start_byte: 2,
            end_byte: 5,
            text: "hello 世界".to_owned(),
        }))
    );

    let ime_commit_no_preedit = ime_to_intent(&Ime::Commit("abc".to_owned()), None);
    assert_eq!(
        ime_commit_no_preedit,
        Some(EditIntent::Text(TextIntent::Insert {
            text: "abc".to_owned(),
        }))
    );
    Ok(())
}

#[test]
fn mouse_hit_testing_wheel_scroll_and_resize_dpr() -> TestResult {
    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;

    let uri = Uri::parse("mem://mouse-test")?;
    session.open_document(uri, "alpha beta\nsecond line\nthird line\n", None, None)?;
    session.resize(800, 600);

    let cw = f64::from(session.atlas().cell_width);
    let ch = f64::from(session.atlas().cell_height);
    let gutter = session.frame().gutter_cols;

    let click_x = (gutter + 3) as f64 * cw + 1.0;
    let click_y = 1.0 * ch + 2.0;
    let intent = some_or_err(
        mouse_to_intent(
            click_x,
            click_y,
            session.atlas(),
            session.frame(),
            session.workspace(),
        ),
        "mouse click should produce SetSelections intent",
    )?;
    assert_eq!(
        intent,
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::cursor("alpha beta\n".len() + 3)],
            primary_index: 0,
        })
    );

    assert_eq!(
        mouse_wheel_to_lines(MouseScrollDelta::LineDelta(0.0, -2.0), 18.0),
        2
    );
    assert_eq!(
        mouse_wheel_to_lines(MouseScrollDelta::LineDelta(0.0, 1.0), 18.0),
        -1
    );

    let cols_before = session.frame().cols;
    let cw_before = session.atlas().cell_width;
    assert!(session.set_scale_factor(2.0));
    assert!(session.atlas().cell_width > cw_before);
    session.resize(800, 600);
    assert!(session.frame().cols < cols_before);
    Ok(())
}

#[test]
fn clipboard_adapter_round_trips() -> TestResult {
    let mut mem = ClipboardAdapter::new(Box::new(MemoryClipboard::default()));
    mem.set_text("slimvim-native-clipboard")?;
    assert_eq!(mem.get_text()?, "slimvim-native-clipboard");

    if cfg!(target_os = "macos") {
        let mut sys = SystemClipboard::new()?;
        let prev = sys.get_text().ok();
        let probe = "slimvim-macos-probe-42";
        sys.set_text(probe)?;
        assert_eq!(sys.get_text()?, probe);
        if let Some(old) = prev {
            let _ = sys.set_text(&old);
        }
    }
    Ok(())
}

#[test]
fn write_cas_save_flow_updates_base_revision_and_detects_conflict() -> TestResult {
    let dir = tempdir()?;
    let file_path = dir.path().join("hello.txt");
    std::fs::write(&file_path, "hello world\n")?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 16 * 1024 * 1024) })?);
    let uri = Uri::file(file_path.to_string_lossy().as_ref())?;
    let read_res = rt.block_on(local.read(&uri))?;

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        local.clone(),
        Some(dir.path()),
    )?;

    session.open_document(
        read_res.uri.clone(),
        &read_res.content,
        Some(read_res.base_revision),
        None,
    )?;

    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "rust ".to_owned(),
        }),
        100,
    )?;
    assert!(session.is_dirty());

    let save_res = rt.block_on(session.save_active_buffer_async())?;
    assert!(matches!(save_res, SaveOutcome::Saved(_)));
    assert!(!session.is_dirty());
    assert_eq!(std::fs::read_to_string(&file_path)?, "rust hello world\n");

    std::fs::write(&file_path, "external change\n")?;
    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "more ".to_owned(),
        }),
        200,
    )?;
    let conflict_res = rt.block_on(session.save_active_buffer_async())?;
    assert!(matches!(conflict_res, SaveOutcome::Conflict(_)));
    assert!(session.is_dirty());
    Ok(())
}

#[test]
fn headless_offscreen_wgpu_renders_all_layers_and_detects_edit_delta() -> TestResult {
    let renderer_res = WgpuRenderer::new_headless();
    let mut renderer = match renderer_res {
        Ok(r) => r,
        Err(OffscreenTargetError::NoAdapter) if !cfg!(target_os = "macos") => {
            eprintln!("skipping headless wgpu offscreen test on non-macOS CI without GPU adapter");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };

    let fonts = load_fonts(None, None)?;
    let width = 640_u32;
    let height = 360_u32;

    let mut atlas = GlyphAtlas::new(&fonts.primary, fonts.fallback.as_deref(), 14.0, 1.25, 1.0)?;
    let theme = ThemeTokens::default();

    let mut blank_frame = RenderFrame::default();
    blank_frame.clip_rect = slimvim_render::frame::RenderClipRect {
        x: 0.0,
        y: 0.0,
        w: width as f32,
        h: height as f32,
    };
    blank_frame.default_bg_rgba = RgbaColor::parse_hex(&theme.background)?.to_f32_array();
    let blank_pixels = renderer.render_offscreen_rgba(width, height, &blank_frame, &mut atlas)?;
    assert_eq!(blank_pixels.len(), (width * height * 4) as usize);

    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;
    let uri = Uri::parse("mem://render-test.rs")?;
    session.open_document(
        uri,
        "fn main() {\n    let box_art = \"╭─╮╱▒\";\n}\n",
        None,
        Some("rust"),
    )?;
    session.resize(width, height);
    session.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(0, 9)],
            primary_index: 0,
        }),
        10,
    )?;

    let mut frame_before = session.frame().clone();
    let pm = PrimitiveMetrics {
        cw: session.atlas().cell_width,
        ch: session.atlas().cell_height,
        baseline: session.atlas().baseline,
        font_size_px: session.atlas().font_size_px,
    };
    emit_underline(
        UnderlineStyle::Curl,
        [40.0, 20.0, 80.0],
        &pm,
        0.0,
        [1.0, 0.3, 0.3, 1.0],
        &mut frame_before.primitive_instances,
    );
    emit_underline(
        UnderlineStyle::Dotted,
        [40.0, 40.0, 80.0],
        &pm,
        0.0,
        [0.3, 0.8, 1.0, 1.0],
        &mut frame_before.primitive_instances,
    );
    emit_underline(
        UnderlineStyle::Dashed,
        [40.0, 60.0, 80.0],
        &pm,
        0.0,
        [0.8, 0.8, 0.3, 1.0],
        &mut frame_before.primitive_instances,
    );

    assert!(
        !frame_before.bg_instances.is_empty(),
        "bg_instances must be non-empty"
    );
    assert!(
        !frame_before.glyph_instances.is_empty(),
        "glyph_instances must be non-empty"
    );
    assert!(
        !frame_before.primitive_instances.is_empty(),
        "primitive_instances must be non-empty"
    );
    assert!(
        !frame_before.overlay_instances.is_empty(),
        "overlay_instances must be non-empty"
    );

    let pixels_before =
        renderer.render_offscreen_rgba(width, height, &frame_before, session.atlas_mut())?;

    let diff_vs_blank = count_differing_pixels(&blank_pixels, &pixels_before);
    assert!(
        diff_vs_blank > 500,
        "expected significant pixel variance vs clear-only frame, got {diff_vs_blank} differing pixels"
    );

    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "println!(\"HELLO METAL\");\n".to_owned(),
        }),
        20,
    )?;
    let (frame_after, atlas_after) = session.frame_and_atlas_mut();
    let pixels_after =
        renderer.render_offscreen_rgba(width, height, frame_after, atlas_after)?;

    let diff_vs_edit = count_differing_pixels(&pixels_before, &pixels_after);
    assert!(
        diff_vs_edit > 100,
        "expected significant pixel delta after EditIntent mutation, got {diff_vs_edit} differing pixels"
    );
    Ok(())
}

fn count_differing_pixels(a: &[u8], b: &[u8]) -> usize {
    let (a_px, _) = a.as_chunks::<4>();
    let (b_px, _) = b.as_chunks::<4>();
    a_px.iter().zip(b_px.iter()).filter(|(pa, pb)| pa != pb).count()
}

fn active_buffer_text(session: &EditorSession) -> String {
    let Some(view) = session.workspace().active_view() else {
        return String::new();
    };
    session
        .workspace()
        .buffer(view.buffer_id)
        .map(slimvim_core::Buffer::text)
        .unwrap_or_default()
}

#[test]
fn clipboard_shortcuts_and_plugin_dispatch_pass_baseline_fallback() -> TestResult {
    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;
    let uri = Uri::parse("mem://fallback-test")?;
    session.open_document(uri, "hello", None, None)?;

    // Disable mode_vim so KeyChords fall through HostBootstrap as PluginDispatch::Pass
    let cfg = ConfigFile {
        disabled_plugins: vec!["mode_vim".to_owned()],
        ..ConfigFile::default()
    };
    session.apply_config(cfg, 0)?;

    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::End,
            modifiers: KeyModifiers::default(),
        }),
        10,
    )?;
    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('!'),
            modifiers: KeyModifiers::default(),
        }),
        20,
    )?;
    assert_eq!(active_buffer_text(&session), "hello!");

    // Select "hello" and copy via Cmd+C, then paste at end via Cmd+V
    session.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::new(0, 5)],
            primary_index: 0,
        }),
        30,
    )?;
    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('c'),
            modifiers: KeyModifiers {
                meta: true,
                ..KeyModifiers::default()
            },
        }),
        40,
    )?;
    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::End,
            modifiers: KeyModifiers::default(),
        }),
        50,
    )?;
    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('v'),
            modifiers: KeyModifiers {
                meta: true,
                ..KeyModifiers::default()
            },
        }),
        60,
    )?;
    assert_eq!(active_buffer_text(&session), "hello!hello");

    // Undo via Cmd+Z
    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('z'),
            modifiers: KeyModifiers {
                meta: true,
                ..KeyModifiers::default()
            },
        }),
        70,
    )?;
    assert_eq!(active_buffer_text(&session), "hello!");
    Ok(())
}

#[test]
fn system_bridge_cmd_s_and_vim_write_persist_to_local_system() -> TestResult {
    let dir = tempdir()?;
    let file_path = dir.path().join("notes.txt");
    std::fs::write(&file_path, "initial\n")?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 16 * 1024 * 1024) })?);
    let canon_file = std::fs::canonicalize(&file_path)?;
    let uri = Uri::file(canon_file.to_string_lossy().as_ref())?;

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        local,
        Some(dir.path()),
    )?;
    session.load_initial_from_provider(&uri, Some("markdown"))?;
    assert!(!session.is_dirty());

    // Enter insert mode via mode_vim, type "ok ", escape, then Cmd+S
    for (idx, key) in [
        KeyCode::Char('i'),
        KeyCode::Char('o'),
        KeyCode::Char('k'),
        KeyCode::Char(' '),
        KeyCode::Escape,
    ]
    .into_iter()
    .enumerate()
    {
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key,
                modifiers: KeyModifiers::default(),
            }),
            (idx as u64 + 1) * 10,
        )?;
    }
    assert!(session.is_dirty());

    session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Char('s'),
            modifiers: KeyModifiers {
                meta: true,
                ..KeyModifiers::default()
            },
        }),
        100,
    )?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while session.is_dirty() && std::time::Instant::now() < deadline {
        let _ = session.poll_system(110)?;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!session.is_dirty(), "Cmd+S should complete WriteCasOk");
    assert_eq!(std::fs::read_to_string(&file_path)?, "ok initial\n");
    Ok(())
}

#[test]
fn partial_dirty_band_atlas_upload_renders_newly_rasterized_glyphs() -> TestResult {
    let mut renderer = match WgpuRenderer::new_headless() {
        Ok(r) => r,
        Err(OffscreenTargetError::NoAdapter) if !cfg!(target_os = "macos") => {
            eprintln!("skipping partial atlas GPU test on non-macOS CI without GPU adapter");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;
    session.open_document(Uri::parse("mem://atlas-band")?, "abc\n", None, None)?;
    session.resize(400, 200);

    let (frame1, atlas1) = session.frame_and_atlas_mut();
    let px1 = renderer.render_offscreen_rgba(400, 200, frame1, atlas1)?;
    assert!(!session.atlas().dirty);

    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "λΣπ".to_owned(),
        }),
        10,
    )?;
    assert!(session.atlas().dirty);
    assert!(!session.atlas().needs_full_upload);

    let (frame2, atlas2) = session.frame_and_atlas_mut();
    let px2 = renderer.render_offscreen_rgba(400, 200, frame2, atlas2)?;
    assert!(!session.atlas().dirty);
    assert!(count_differing_pixels(&px1, &px2) > 40);
    Ok(())
}

#[test]
fn cli_language_inference_and_edge_cases() -> TestResult {
    // Issue #73: infer_language_id handles .tsx and rejects extensionless/dotfile names.
    assert_eq!(infer_language_id("src/App.tsx"), Some("tsx"));
    assert_eq!(infer_language_id("rs"), None);
    assert_eq!(infer_language_id("/dir.rs/Makefile"), None);
    assert_eq!(infer_language_id("/dir/.rs"), None);

    let tsx_remote =
        parse_args_from(["slimvim", "--remote", "ws://127.0.0.1:8086/ws", "/workspace/App.tsx"])?
            .resolve_launch_target()?;
    assert_eq!(tsx_remote.language_id.as_deref(), Some("tsx"));

    let tsx_local = parse_args_from(["slimvim", "src/App.tsx"])?.resolve_launch_target()?;
    assert_eq!(tsx_local.language_id.as_deref(), Some("tsx"));

    for non_lang_path in ["rs", "/dir.rs/Makefile", "/dir/.rs"] {
        let remote_target = parse_args_from([
            "slimvim",
            "--remote",
            "ws://127.0.0.1:8086/ws",
            non_lang_path,
        ])?
        .resolve_launch_target()?;
        assert_eq!(
            remote_target.language_id, None,
            "remote CLI target for {non_lang_path:?} should not infer a language"
        );

        let local_target =
            parse_args_from(["slimvim", non_lang_path])?.resolve_launch_target()?;
        assert_eq!(
            local_target.language_id, None,
            "local CLI target for {non_lang_path:?} should not infer a language"
        );
    }

    // Issue #75.2: CliArgs invalid --remote URL, --workspace override, and mem:// URI cases.
    let invalid_remote =
        parse_args_from(["slimvim", "--remote", "http://127.0.0.1:8086/ws"])?
            .resolve_launch_target();
    assert!(matches!(invalid_remote, Err(CliError::InvalidRemoteUrl(_))));

    let ws_dir = tempdir()?;
    let ws_canon = std::fs::canonicalize(ws_dir.path())?;
    let ws_str = ws_dir.path().to_string_lossy().into_owned();
    let local_ws = parse_args_from(["slimvim", "--workspace", &ws_str, "mem://notes"])?
        .resolve_launch_target()?;
    assert_eq!(
        local_ws.mode,
        LaunchMode::Local {
            workspace_root: ws_canon.clone(),
        }
    );
    assert_eq!(local_ws.initial_uri.as_str(), "mem://notes");
    assert!(local_ws.initial_uri.is_mem());
    assert_eq!(local_ws.language_id, None);

    let local_ws_rel = parse_args_from(["slimvim", "--workspace", &ws_str, "sub/file.rs"])?
        .resolve_launch_target()?;
    assert_eq!(
        local_ws_rel.mode,
        LaunchMode::Local {
            workspace_root: ws_canon,
        }
    );
    assert_eq!(local_ws_rel.language_id.as_deref(), Some("rust"));

    let remote_ws_rel = parse_args_from([
        "slimvim",
        "--remote",
        "wss://example.com/ws",
        "--workspace",
        "/srv/project",
        "src/lib.rs",
    ])?
    .resolve_launch_target()?;
    assert_eq!(
        remote_ws_rel.initial_uri.as_str(),
        "file:///srv/project/src/lib.rs"
    );
    assert_eq!(remote_ws_rel.language_id.as_deref(), Some("rust"));

    let remote_mem = parse_args_from([
        "slimvim",
        "--remote",
        "ws://127.0.0.1:8086/ws",
        "mem://scratch/notes.rs",
    ])?
    .resolve_launch_target()?;
    assert_eq!(remote_mem.initial_uri.as_str(), "mem://scratch/notes.rs");
    assert!(remote_mem.initial_uri.is_mem());
    assert_eq!(remote_mem.language_id.as_deref(), Some("rust"));

    let invalid_mem = parse_args_from(["slimvim", "mem://"])?.resolve_launch_target();
    assert!(matches!(invalid_mem, Err(CliError::InvalidUri(_))));
    Ok(())
}

struct DaemonGuard {
    handle: tokio::task::AbortHandle,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[test]
fn remote_system_client_session_loads_and_saves_against_daemon() -> TestResult {
    let dir = tempdir()?;
    let canon_root = std::fs::canonicalize(dir.path())?;
    let file_path = canon_root.join("main.rs");
    std::fs::write(&file_path, "fn main() {}\n")?;
    let file_uri = Uri::file(file_path.to_string_lossy().as_ref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (addr, _daemon_guard) = rt.block_on(async {
        let cfg = DaemonConfig::new(dir.path().to_path_buf());
        let state = AppState::new(cfg)?;
        let router = build_router(state);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok::<_, Box<dyn std::error::Error>>((
            addr,
            DaemonGuard {
                handle: handle.abort_handle(),
            },
        ))
    })?;

    let ws_url = format!("ws://{addr}{WS_ROUTE}");
    let client = Arc::new(rt.block_on(SystemClient::connect(&ws_url))?);

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        client,
        None,
    )?;

    session.load_initial_from_provider(&file_uri, Some("rust"))?;
    assert_eq!(active_buffer_text(&session), "fn main() {}\n");
    assert!(!session.is_dirty());

    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "// ".to_owned(),
        }),
        10,
    )?;
    assert!(session.is_dirty());

    session.queue_save_active_buffer()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while session.is_dirty() && std::time::Instant::now() < deadline {
        let _ = session.poll_system(20)?;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert!(
        !session.is_dirty(),
        "remote SystemClient save should clear dirty flag via WriteCasOk"
    );
    assert_eq!(std::fs::read_to_string(&file_path)?, "// fn main() {}\n");
    let status = some_or_err(session.status_text(), "expected status text after save")?;
    assert!(
        status.starts_with("Written "),
        "unexpected save status: {status}"
    );
    Ok(())
}

#[test]
fn queue_save_active_buffer_and_poll_system_handle_write_cas_conflict() -> TestResult {
    let dir = tempdir()?;
    let canon_root = std::fs::canonicalize(dir.path())?;
    let file_path = canon_root.join("conflict.txt");
    std::fs::write(&file_path, "initial\n")?;
    let uri = Uri::file(file_path.to_string_lossy().as_ref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 16 * 1024 * 1024) })?);

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        local,
        Some(dir.path()),
    )?;

    session.load_initial_from_provider(&uri, None)?;
    assert!(!session.is_dirty());

    // Modify disk file externally to trigger a CAS conflict on queued save.
    std::fs::write(&file_path, "external update\n")?;
    session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "local ".to_owned(),
        }),
        10,
    )?;
    assert!(session.is_dirty());

    session.queue_save_active_buffer()?;
    assert_eq!(session.status_text(), Some("Saving..."));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut got_response = false;
    while std::time::Instant::now() < deadline {
        if session.poll_system(20)? {
            got_response = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        got_response,
        "poll_system should receive WriteCasConflict response"
    );
    assert!(
        session.is_dirty(),
        "dirty flag should remain set after WriteCasConflict"
    );
    let status = some_or_err(session.status_text(), "expected conflict status text")?;
    assert!(
        status.starts_with("Write conflict on ") && status.contains("conflict.txt"),
        "unexpected conflict status: {status}"
    );
    assert_eq!(std::fs::read_to_string(&file_path)?, "external update\n");
    Ok(())
}

#[test]
fn load_initial_from_provider_missing_file_sets_new_file_status() -> TestResult {
    let dir = tempdir()?;
    let canon_root = std::fs::canonicalize(dir.path())?;
    let missing_path = canon_root.join("brand_new.rs");
    let uri = Uri::file(missing_path.to_string_lossy().as_ref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 16 * 1024 * 1024) })?);

    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        local,
        Some(dir.path()),
    )?;

    session.load_initial_from_provider(&uri, Some("rust"))?;
    assert_eq!(active_buffer_text(&session), "");
    assert!(!session.is_dirty());
    assert_eq!(
        session.status_text(),
        Some(format!("New file {}", uri.path()).as_str())
    );
    Ok(())
}

#[test]
fn baseline_page_up_page_down_and_normal_mode_on_transaction_clamping() -> TestResult {
    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;

    // 1. In Normal mode, baseline TextIntent::Insert should trigger mode_vim::on_transaction clamping.
    session.open_document(Uri::parse("mem://clamp-test")?, "", None, None)?;
    assert!(session.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "ab".to_owned(),
        }),
        10,
    )?);
    assert_eq!(active_buffer_text(&session), "ab");
    let head_after_insert = some_or_err(
        session.workspace().active_view(),
        "expected active view",
    )?
    .selections()
    .primary()
    .head;
    assert_eq!(
        head_after_insert, 1,
        "Normal mode on_transaction must clamp cursor onto 'b'"
    );

    // 2. PageDown / PageUp parity in both modal (Pass) and modeless modes.
    let many_lines = (0..80)
        .map(|i| format!("line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    session.open_document(Uri::parse("mem://page-test")?, &many_lines, None, None)?;
    session.resize(800, 220);
    let page_rows = some_or_err(
        session.workspace().active_view(),
        "expected active view",
    )?
    .viewport
    .height_rows
    .max(1);

    assert!(session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::PageDown,
            modifiers: KeyModifiers::default(),
        }),
        20,
    )?);
    let view_after_down = some_or_err(
        session.workspace().active_view(),
        "expected active view",
    )?;
    let buf_after_down = some_or_err(
        session.workspace().buffer(view_after_down.buffer_id),
        "expected active buffer",
    )?;
    let (line_after_down, _) = buf_after_down.utf8_byte_to_line_col_utf8(
        view_after_down.selections().primary().head,
    );
    assert_eq!(line_after_down, page_rows);
    assert_eq!(view_after_down.viewport.scroll_line, page_rows);

    assert!(session.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::PageUp,
            modifiers: KeyModifiers::default(),
        }),
        30,
    )?);
    let view_after_up = some_or_err(
        session.workspace().active_view(),
        "expected active view",
    )?;
    let buf_after_up = some_or_err(
        session.workspace().buffer(view_after_up.buffer_id),
        "expected active buffer",
    )?;
    let (line_after_up, _) = buf_after_up.utf8_byte_to_line_col_utf8(
        view_after_up.selections().primary().head,
    );
    assert_eq!(line_after_up, 0);
    assert_eq!(view_after_up.viewport.scroll_line, 0);
    Ok(())
}

#[test]
fn macos_styled_fonts_relative_window_title_and_translucent_float_blur() -> TestResult {
    let fonts = load_fonts(None, None)?;
    assert!(fonts.bold.is_some(), "expected JetBrainsMono-Bold.ttf asset");
    assert!(
        fonts.italic.is_some(),
        "expected JetBrainsMono-Italic.ttf asset"
    );

    let dir = tempdir()?;
    let sub = dir.path().join("src");
    std::fs::create_dir_all(&sub)?;
    let file_path = sub.join("lib.rs");
    std::fs::write(&file_path, "pub fn alpha() -> i32 { 42 }\n// comment\n")?;
    let canon = std::fs::canonicalize(&file_path)?;
    let uri = Uri::file(canon.to_string_lossy().as_ref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let local = Arc::new(rt.block_on(async { LocalSystem::new(dir.path(), 1024 * 1024) })?);

    let mut session = EditorSession::new_with_provider(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
        rt.handle().clone(),
        local,
        Some(dir.path()),
    )?;
    session.set_styled_fonts(fonts.bold.as_deref(), fonts.italic.as_deref())?;
    session.load_initial_from_provider(&uri, Some("rust"))?;
    session.resize(640, 400);

    let title = session.window_title();
    assert!(
        title.contains("src/lib.rs"),
        "expected workspace-relative path in window_title: {title}"
    );
    assert!(
        !title.contains("file://"),
        "window_title should not show raw file:// URI: {title}"
    );

    let mut renderer = match WgpuRenderer::new_headless() {
        Ok(r) => r,
        Err(OffscreenTargetError::NoAdapter) if !cfg!(target_os = "macos") => {
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };

    let (base_frame, base_atlas) = session.frame_and_atlas_mut();
    let base_pixels = renderer.render_offscreen_rgba(640, 400, base_frame, base_atlas)?;

    // Open Picker floating overlay (`has_blend == true`) and render with backdrop blur + shadow
    session.dispatch_intent(
        EditIntent::Command {
            name: "picker.files".to_owned(),
            args: Vec::new(),
        },
        20,
    )?;
    assert!(
        session.frame().layers.iter().any(|l| l.has_blend),
        "expected translucent floating layer for Picker"
    );

    renderer.set_floating_opacity(0.90);
    renderer.set_backdrop_blur(true);
    let (blur_frame, blur_atlas) = session.frame_and_atlas_mut();
    let blur_pixels = renderer.render_offscreen_rgba(640, 400, blur_frame, blur_atlas)?;
    assert!(
        count_differing_pixels(&base_pixels, &blur_pixels) > 500,
        "expected floating overlay with backdrop blur to change rendered pixels"
    );

    renderer.set_backdrop_blur(false);
    renderer.set_floating_opacity(1.0);
    let (opaque_frame, opaque_atlas) = session.frame_and_atlas_mut();
    let opaque_pixels = renderer.render_offscreen_rgba(640, 400, opaque_frame, opaque_atlas)?;
    assert!(
        count_differing_pixels(&blur_pixels, &opaque_pixels) > 200,
        "expected translucent blurred float to differ from opaque float"
    );
    Ok(())
}

#[test]
fn macos_session_syncs_plus_and_star_registers_with_clipboard_adapter() -> TestResult {
    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;
    session.open_document(Uri::parse("mem://macos-clip")?, "first line\nsecond", None, None)?;

    // `"+yy` yanks line into native ClipboardAdapter
    for (idx, ch) in ['"', '+', 'y', 'y'].into_iter().enumerate() {
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Char(ch),
                modifiers: KeyModifiers::default(),
            }),
            (idx as u64) + 10,
        )?;
    }
    assert_eq!(session.clipboard_mut().get_text()?, "first line\n");

    // External native clipboard update is read by `"*p`
    session.clipboard_mut().set_text("OS_CLIP")?;
    for (idx, ch) in ['j', '"', '*', 'p'].into_iter().enumerate() {
        session.dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Char(ch),
                modifiers: KeyModifiers::default(),
            }),
            (idx as u64) + 30,
        )?;
    }
    assert_eq!(active_buffer_text(&session), "first line\nsOS_CLIPecond");
    Ok(())
}

#[test]
fn macos_session_applies_display_options_for_number_relativenumber_and_cursorline() -> TestResult {
    let fonts = load_fonts(None, None)?;
    let mut session = EditorSession::new_in_memory(
        &fonts.primary,
        fonts.fallback.as_deref(),
        14.0,
        1.25,
        1.0,
        ClipboardAdapter::new(Box::new(MemoryClipboard::default())),
    )?;
    session.open_document(Uri::parse("mem://macos-opts")?, "one\ntwo\nthree\n", None, None)?;
    session.resize(800, 600);

    let default_gutter = session.frame().gutter_cols;
    let default_width_cols = session.workspace().active_view().map(|v| v.viewport.width_cols);
    assert!(default_gutter > 0);
    assert_eq!(session.frame().cursor_visual_col, Some(default_gutter));

    // `:set nonumber` hides the gutter and expands viewport.width_cols on macOS
    session.dispatch_intent(
        EditIntent::Command {
            name: "vim.ex".to_owned(),
            args: vec!["set nonumber".to_owned()],
        },
        10,
    )?;
    assert_eq!(session.frame().gutter_cols, 0);
    assert_eq!(session.frame().cursor_visual_col, Some(0));
    assert_eq!(
        session.workspace().active_view().map(|v| v.viewport.width_cols),
        default_width_cols.map(|w| w + default_gutter)
    );

    // `:set relativenumber` restores the gutter with relative numbering (cursor on line 0 -> " 0 ")
    session.dispatch_intent(
        EditIntent::Command {
            name: "vim.ex".to_owned(),
            args: vec!["set relativenumber".to_owned()],
        },
        20,
    )?;
    assert_eq!(session.frame().gutter_cols, default_gutter);
    assert_eq!(session.frame().cursor_visual_col, Some(default_gutter));
    assert_eq!(
        session.frame().gutter_texts.get(0..3),
        Some(&[" 0 ".to_owned(), " 1 ".to_owned(), " 2 ".to_owned()][..])
    );

    // `:set nocursorline` removes line_highlight quad emission from the pane layer
    let hl_rgba = slimvim_plugins::ResolvedTheme::default()
        .line_highlight
        .to_f32_array();
    let pane_bg_has_highlight = |frame: &slimvim_render::frame::RenderFrame| {
        let pane_layer = frame
            .layers
            .iter()
            .find(|l| l.kind == slimvim_render::frame::LayerKind::Pane);
        let Some(pane) = pane_layer else {
            return false;
        };
        let quads = frame
            .bg_instances
            .as_chunks::<{ slimvim_render::frame::QUAD_STRIDE_FLOATS }>()
            .0;
        quads
            .get(pane.bg.start..pane.bg.start + pane.bg.count)
            .is_some_and(|slice| slice.iter().any(|q| q[4..8] == hl_rgba))
    };
    assert!(
        pane_bg_has_highlight(session.frame()),
        "expected line_highlight quad in pane layer before nocursorline"
    );
    session.dispatch_intent(
        EditIntent::Command {
            name: "vim.ex".to_owned(),
            args: vec!["set nocursorline".to_owned()],
        },
        30,
    )?;
    assert!(
        !pane_bg_has_highlight(session.frame()),
        "expected no line_highlight quad in pane layer after :set nocursorline"
    );
    Ok(())
}
