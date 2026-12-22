#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_config::parse_config_toml;
use slimvim_core::{EditIntent, KeyChord, KeyCode, KeyModifiers, Selection, TextIntent, Workspace};
use slimvim_plugins::{
    COMMAND_PALETTE_OVERLAY_ID, ClipboardPlugin, CommandDescriptor, CommandPalettePlugin,
    ConflictPlugin, FileBrowserPlugin, FocusTarget, HostBootstrap, LspClientPlugin,
    ModeTouchPlugin, ModeVimPlugin, OverlayKind, PICKER_OVERLAY_ID, PickerPlugin, PluginDispatch,
    SettingsPlugin, WHICH_KEY_OVERLAY_ID, format_key_chord, format_key_sequence,
    parse_key_sequence, parse_key_sequence_with_leaders,
};
use slimvim_protocol::{BaseRevision, Uri};

fn chord(key: KeyCode) -> KeyChord {
    KeyChord {
        key,
        modifiers: KeyModifiers::default(),
    }
}

fn char_chord(c: char) -> KeyChord {
    chord(KeyCode::Char(c))
}

fn ctrl_chord(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    }
}

fn meta_chord(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers {
            meta: true,
            ..KeyModifiers::default()
        },
    }
}

fn file_uri(path: &str) -> Uri {
    Uri::file(path).unwrap_or_else(|e| panic!("file uri: {e}"))
}

fn test_host(root_path: &str) -> HostBootstrap {
    let mut ws = Workspace::new();
    ws.open_buffer(
        file_uri(&format!("{root_path}/main.rs")),
        "hello world\nsecond line\n",
        Some(BaseRevision::new(24, "sha-main")),
        None,
    )
    .unwrap_or_else(|e| panic!("open buffer: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ConflictPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("conflict: {e}"));
    host.register_plugin(Box::new(LspClientPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("lsp_client: {e}"));
    host.register_plugin(Box::new(PickerPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("picker: {e}"));
    host.register_plugin(Box::new(FileBrowserPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("file_browser: {e}"));
    host.register_plugin(Box::new(ModeTouchPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("mode_touch: {e}"));
    let _ = host.set_plugin_enabled("mode_touch", false, 0);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("mode_vim: {e}"));
    host.register_plugin(Box::new(ClipboardPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("clipboard: {e}"));
    host.register_plugin(
        Box::new(SettingsPlugin::new().with_root_uri(file_uri(root_path))),
        0,
    )
    .unwrap_or_else(|e| panic!("settings: {e}"));
    host.register_plugin(Box::new(CommandPalettePlugin::new()), 0)
        .unwrap_or_else(|e| panic!("command_palette: {e}"));
    host
}

fn send_key(host: &mut HostBootstrap, k: KeyChord, now_ms: u64) -> PluginDispatch {
    host.dispatch_intent(EditIntent::KeyChord(k), now_ms)
        .unwrap_or_else(|e| panic!("dispatch key: {e}"))
        .dispatch
}

fn cursor_byte(host: &HostBootstrap) -> usize {
    host.workspace()
        .active_view()
        .map_or(0, |v| v.selections().primary().head)
}

#[test]
fn leader_and_localleader_key_tokens_parse_format_and_remap_via_toml() {
    let default_leader = parse_key_sequence("<leader> p").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(default_leader, vec![char_chord(' '), char_chord('p')]);

    let default_local = parse_key_sequence("<LocalLeader> h").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(default_local, vec![char_chord('\\'), char_chord('h')]);

    assert_eq!(format_key_chord(&char_chord(' ')), "<Space>");
    assert_eq!(format_key_chord(&ctrl_chord('k')), "<C-k>");
    assert_eq!(format_key_chord(&meta_chord('k')), "<M-k>");
    assert_eq!(format_key_chord(&char_chord('\\')), "\\");
    assert_eq!(format_key_chord(&char_chord('f')), "f");
    assert_eq!(
        format_key_sequence(&[char_chord(' '), char_chord('f'), char_chord('f')]),
        "<Space> f f"
    );

    let custom = parse_key_sequence_with_leaders(
        "<leader> f <localleader>",
        &[char_chord(',')],
        &[char_chord(';')],
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        custom,
        vec![char_chord(','), char_chord('f'), char_chord(';')]
    );

    let toml = r#"
[plugin_settings.command_palette]
leader = ","
localleader = ";"
which_key = true

[[keymaps]]
mode = "normal"
sequence = "<leader> x"
command = "colorscheme.list"
"#;
    let cfg = parse_config_toml(toml).unwrap_or_else(|e| panic!("parse_config_toml: {e}"));
    let mut host = test_host("/workspace");
    host.apply_config(cfg, 1)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    // Custom `<leader> x` user binding works
    assert_eq!(send_key(&mut host, char_chord(','), 10), PluginDispatch::Pending);
    assert_eq!(send_key(&mut host, char_chord('x'), 20), PluginDispatch::Handled);
    assert!(
        host.status_message()
            .unwrap_or("")
            .contains("colorschemes:")
    );

    // Plugin keymap `<leader> e` moved from `<Space> e` to `, e`
    assert_eq!(send_key(&mut host, char_chord(','), 30), PluginDispatch::Pending);
    assert_eq!(send_key(&mut host, char_chord('e'), 40), PluginDispatch::Handled);
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some("file_browser.overlay")
    );
}

#[test]
fn which_key_opens_narrows_executes_cancels_cleanly_and_uses_leader_timeout() {
    let mut host = test_host("/workspace");
    assert_eq!(cursor_byte(&host), 0);

    // 1. Pressing `<Space>` opens non-focus-capturing Which-Key popup
    assert_eq!(send_key(&mut host, char_chord(' '), 10), PluginDispatch::Pending);
    let ov = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected which_key overlay"));
    assert_eq!(ov.id, WHICH_KEY_OVERLAY_ID);
    assert_eq!(ov.kind, OverlayKind::Modal);
    assert!(!ov.captures_focus);
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));
    assert!(ov.items.iter().any(|item| item.label.starts_with("f  ->  +")));
    assert!(ov.items.iter().any(|item| item.label.starts_with("p  ->")));
    assert!(ov.items.iter().any(|item| item.label.starts_with("e  ->")));

    // 2. Does NOT time out at 500ms; DOES time out at 5000ms
    assert!(
        host.tick_timeouts(600)
            .unwrap_or_else(|e| panic!("tick 600: {e}"))
            .is_none()
    );
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(WHICH_KEY_OVERLAY_ID)
    );

    // 3. Pressing `<Esc>` dismisses Which-Key cleanly WITHOUT moving cursor!
    let esc_dispatch = send_key(&mut host, chord(KeyCode::Escape), 650);
    assert_eq!(esc_dispatch, PluginDispatch::Handled);
    assert!(host.active_overlay().is_none());
    assert!(host.keymap_resolver().pending_sequence().is_empty());
    assert_eq!(cursor_byte(&host), 0);

    // 4. `<Space>` -> `f` narrows Which-Key to `f`/`g`/`b`; `f` executes `picker.files`
    send_key(&mut host, char_chord(' '), 700);
    send_key(&mut host, char_chord('f'), 750);
    let narrowed = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected narrowed which_key"));
    assert_eq!(narrowed.id, WHICH_KEY_OVERLAY_ID);
    assert!(narrowed.title.contains("<Space> f"));
    assert!(narrowed.items.iter().any(|item| item.label.starts_with("f  ->")));
    assert!(narrowed.items.iter().any(|item| item.label.starts_with("g  ->")));
    assert!(narrowed.items.iter().any(|item| item.label.starts_with("b  ->")));

    send_key(&mut host, char_chord('f'), 800);
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(PICKER_OVERLAY_ID)
    );
    send_key(&mut host, chord(KeyCode::Escape), 850);
    assert!(host.active_overlay().is_none());

    // 5. `<localleader>` (`\`) shows localleader bindings and executes `<localleader> c`
    send_key(&mut host, char_chord('\\'), 900);
    let local_ov = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected localleader which_key"));
    assert_eq!(local_ov.id, WHICH_KEY_OVERLAY_ID);
    assert!(local_ov.items.iter().any(|i| i.label.starts_with("h  ->")));
    assert!(local_ov.items.iter().any(|i| i.label.starts_with("d  ->")));
    assert!(local_ov.items.iter().any(|i| i.label.starts_with("c  ->")));
    send_key(&mut host, char_chord('c'), 950);
    assert!(host.active_overlay().is_none());
    assert!(host.status_message().unwrap_or("").contains("colorschemes:"));

    // 6. 5000ms timeout dismisses Which-Key
    send_key(&mut host, char_chord(' '), 1000);
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(WHICH_KEY_OVERLAY_ID)
    );
    let timed_out = host
        .tick_timeouts(6100)
        .unwrap_or_else(|e| panic!("tick 6100: {e}"));
    assert!(timed_out.is_some());
    assert!(host.active_overlay().is_none());

    // 7. Clicking/activating Which-Key items drills into group and closes via `which_key.close`
    send_key(&mut host, char_chord(' '), 6200);
    let f_idx = host
        .active_overlay()
        .and_then(|o| o.items.iter().position(|i| i.label.starts_with("f  ->")))
        .unwrap_or_else(|| panic!("missing f group"));
    host.dispatch_command("which_key.select_index", &[f_idx.to_string()], 6210)
        .unwrap_or_else(|e| panic!("select_index: {e}"));
    host.dispatch_command("which_key.activate", &[], 6220)
        .unwrap_or_else(|e| panic!("activate f: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(WHICH_KEY_OVERLAY_ID)
    );
    assert!(
        host.active_overlay()
            .is_some_and(|o| o.title.contains("<Space> f"))
    );
    host.dispatch_command("which_key.close", &[], 6230)
        .unwrap_or_else(|e| panic!("which_key.close: {e}"));
    assert!(host.active_overlay().is_none());
    assert!(host.keymap_resolver().pending_sequence().is_empty());
}

#[test]
fn command_palette_lists_bound_and_unbound_commands_filters_executes_and_routes_host_commands() {
    let mut host = test_host("/workspace");
    host.register_host_command(CommandDescriptor {
        id: "view.toggle_touch".to_owned(),
        title: "Toggle Touch / Desktop View".to_owned(),
        category: "View".to_owned(),
    });

    // Open via `<M-k>` (Cmd+K)
    send_key(&mut host, meta_chord('k'), 10);
    let ov = host
        .active_overlay()
        .unwrap_or_else(|| panic!("expected palette overlay"));
    assert_eq!(ov.id, COMMAND_PALETTE_OVERLAY_ID);
    assert_eq!(ov.kind, OverlayKind::Picker);
    assert!(ov.captures_focus);
    assert!(matches!(
        host.focus_target(),
        FocusTarget::Overlay(id) if id == COMMAND_PALETTE_OVERLAY_ID
    ));

    // Contains both bound and unbound commands
    assert!(ov.items.iter().any(|i| i.id == "palette.open"));
    assert!(ov.items.iter().any(|i| i.id == "vim.undo"));
    assert!(ov.items.iter().any(|i| i.id == "settings.save"));
    assert!(ov.items.iter().any(|i| i.id == "view.toggle_touch"));

    // Pressing `<M-k>` or `<Esc>` toggles closed
    send_key(&mut host, meta_chord('k'), 20);
    assert!(host.active_overlay().is_none());

    // Open via `<C-k>` (Ctrl+K), type `"toggle touch"`, press Enter -> queues host command outbox
    send_key(&mut host, ctrl_chord('k'), 30);
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(COMMAND_PALETTE_OVERLAY_ID)
    );
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "toggle touch".to_owned(),
        }),
        40,
    )
    .unwrap_or_else(|e| panic!("insert filter: {e}"));
    let filtered = host
        .active_overlay()
        .unwrap_or_else(|| panic!("filtered palette"));
    assert_eq!(
        filtered.items.first().map(|i| i.id.as_str()),
        Some("view.toggle_touch")
    );
    send_key(&mut host, chord(KeyCode::Enter), 50);
    assert!(host.active_overlay().is_none());
    assert_eq!(
        host.take_host_command_outbox(),
        vec![("view.toggle_touch".to_owned(), Vec::new())]
    );

    // Open via `<leader> p`, filter for `enew`, press Enter -> opens new scratch buffer
    let initial_buf_count = host.workspace().buffer_ids().len();
    send_key(&mut host, char_chord(' '), 60);
    send_key(&mut host, char_chord('p'), 70);
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(COMMAND_PALETTE_OVERLAY_ID)
    );
    host.dispatch_intent(
        EditIntent::Text(TextIntent::Insert {
            text: "new buffer".to_owned(),
        }),
        80,
    )
    .unwrap_or_else(|e| panic!("insert new buffer: {e}"));
    send_key(&mut host, chord(KeyCode::Enter), 90);
    assert!(host.active_overlay().is_none());
    assert_eq!(host.workspace().buffer_ids().len(), initial_buf_count + 1);
}

#[test]
fn settings_live_adjust_omits_status_spam_and_oneshot_status_clears_on_next_action() {
    let mut host = test_host("/workspace");

    // 1. Open Settings and adjust FloatingOpacity -> status_message remains None
    host.dispatch_command("settings.open", &[], 10)
        .unwrap_or_else(|e| panic!("settings.open: {e}"));
    let op_idx = host
        .active_overlay()
        .and_then(|o| o.items.iter().position(|i| i.id == "floating_opacity"))
        .unwrap_or_else(|| panic!("missing floating_opacity row"));
    host.dispatch_command("settings.select_index", &[op_idx.to_string()], 11)
        .unwrap_or_else(|e| panic!("select floating_opacity: {e}"));
    host.dispatch_command("settings.adjust", &["-1".to_owned()], 12)
        .unwrap_or_else(|e| panic!("adjust floating_opacity: {e}"));
    assert_eq!(host.status_message(), None);

    // Also verify Colorscheme, FontSize, SoftWrap live tweaks do not spam status_message
    host.dispatch_command("settings.select_index", &["0".to_owned()], 13)
        .unwrap_or_else(|e| panic!("select colorscheme: {e}"));
    host.dispatch_command("settings.adjust", &["1".to_owned()], 14)
        .unwrap_or_else(|e| panic!("adjust colorscheme: {e}"));
    assert_eq!(host.status_message(), None);

    // SettingsPlugin also exposes `plugin.command_palette` toggle
    assert!(
        host.active_overlay()
            .is_some_and(|o| o.items.iter().any(|i| i.id == "plugin.command_palette"))
    );

    send_key(&mut host, char_chord('q'), 15);
    assert!(host.active_overlay().is_none());

    // 2. One-shot status message (e.g. `:set number?`) does NOT clear on SetSelections,
    //    DOES clear on next KeyChord or Text insert.
    host.dispatch_command("vim.ex", &["set number?".to_owned()], 20)
        .unwrap_or_else(|e| panic!(":set number?: {e}"));
    assert_eq!(host.status_message(), Some("number"));

    host.dispatch_intent(
        EditIntent::Text(TextIntent::SetSelections {
            selections: vec![Selection::cursor(2)],
            primary_index: 0,
        }),
        25,
    )
    .unwrap_or_else(|e| panic!("SetSelections: {e}"));
    assert_eq!(host.status_message(), Some("number"));

    send_key(&mut host, char_chord('l'), 30);
    assert_eq!(host.status_message(), None);

    // 3. Macro recording `"recording @a"` persists across keystrokes until `q` stops recording
    send_key(&mut host, char_chord('q'), 40);
    send_key(&mut host, char_chord('a'), 50);
    assert_eq!(host.status_message(), Some("recording @a"));
    send_key(&mut host, char_chord('l'), 60);
    assert_eq!(host.status_message(), Some("recording @a"));
    send_key(&mut host, char_chord('q'), 70);
    assert_eq!(host.status_message(), None);

    // 4. `:Commands` and `:Palette` open the Command Palette overlay
    host.dispatch_command("vim.ex", &["Commands".to_owned()], 80)
        .unwrap_or_else(|e| panic!(":Commands: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(COMMAND_PALETTE_OVERLAY_ID)
    );
    send_key(&mut host, chord(KeyCode::Escape), 90);
    assert!(host.active_overlay().is_none());

    host.dispatch_command("vim.ex", &["Palette".to_owned()], 100)
        .unwrap_or_else(|e| panic!(":Palette: {e}"));
    assert_eq!(
        host.active_overlay().map(|o| o.id.as_str()),
        Some(COMMAND_PALETTE_OVERLAY_ID)
    );
}
