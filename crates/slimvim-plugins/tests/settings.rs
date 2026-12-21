#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_config::parse_config_toml;
use slimvim_core::{EditIntent, KeyChord, KeyCode, KeyModifiers, Workspace};
use slimvim_plugins::{
    ClipboardPlugin, ConflictPlugin, FileBrowserPlugin, FocusTarget, HostBootstrap,
    LspClientPlugin, ModeTouchPlugin, ModeVimPlugin, OverlayKind, PickerPlugin,
    SETTINGS_OVERLAY_ID, SettingsPlugin, UiSettings,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, ErrorCode, FileMetadata, ProtocolError, RequestId, SystemRequest,
    SystemResponse, SystemResponseEnvelope, Uri, builtin_colorscheme_names,
};

fn chord(key: KeyCode) -> KeyChord {
    KeyChord {
        key,
        modifiers: KeyModifiers::default(),
    }
}

fn char_chord(c: char) -> KeyChord {
    chord(KeyCode::Char(c))
}

fn file_uri(path: &str) -> Uri {
    Uri::file(path).unwrap_or_else(|e| panic!("file uri: {e}"))
}

fn test_host_with_all_plugins(root_path: &str) -> HostBootstrap {
    let mut ws = Workspace::new();
    ws.open_buffer(
        file_uri(&format!("{root_path}/main.rs")),
        "fn main() {}\n",
        Some(BaseRevision::new(13, "sha-main")),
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
    host
}

fn pop_request(host: &mut HostBootstrap) -> (RequestId, SystemRequest) {
    let mut reqs = host.drain_system_requests();
    assert!(!reqs.is_empty(), "expected at least one SystemRequest");
    let first = reqs.remove(0);
    (first.id, first.request)
}

fn item_index(host: &HostBootstrap, id: &str) -> usize {
    host.active_overlay()
        .and_then(|ov| ov.items.iter().position(|item| item.id == id))
        .unwrap_or_else(|| panic!("missing overlay item '{id}'"))
}

#[test]
fn space_comma_opens_settings_and_cycles_colorscheme_live() {
    let mut host = test_host_with_all_plugins("/workspace");

    // `<Space> ,` opens settings modal
    host.dispatch_intent(EditIntent::KeyChord(char_chord(' ')), 10)
        .unwrap_or_else(|e| panic!("space: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(char_chord(',')), 20)
        .unwrap_or_else(|e| panic!("comma: {e}"));

    assert!(matches!(
        host.focus_target(),
        FocusTarget::Overlay(id) if id == SETTINGS_OVERLAY_ID
    ));
    let ov = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    assert_eq!(ov.kind, OverlayKind::Modal);
    assert_eq!(ov.selected_index, 0);
    assert_eq!(host.theme().name, "slimvim-default");

    // Pressing `l` on row 0 (Colorscheme) cycles to next built-in preset with instant live preview
    host.dispatch_intent(EditIntent::KeyChord(char_chord('l')), 30)
        .unwrap_or_else(|e| panic!("l: {e}"));
    let expected_second = builtin_colorscheme_names()
        .get(1)
        .copied()
        .unwrap_or("tokyonight-night");
    assert_eq!(host.theme().name, expected_second);
    assert_eq!(host.config().theme.name, expected_second);
    assert_eq!(
        host.active_overlay()
            .and_then(|o| o.items.first())
            .and_then(|i| i.detail.as_deref()),
        Some(expected_second)
    );

    // Pressing `h` cycles back to slimvim-default
    host.dispatch_intent(EditIntent::KeyChord(char_chord('h')), 40)
        .unwrap_or_else(|e| panic!("h: {e}"));
    assert_eq!(host.theme().name, "slimvim-default");

    // `q` closes settings overlay and restores buffer focus
    host.dispatch_intent(EditIntent::KeyChord(char_chord('q')), 50)
        .unwrap_or_else(|e| panic!("q: {e}"));
    assert!(host.active_overlay().is_none());
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));
}

#[test]
fn settings_adjusts_ui_metrics_viewport_options_and_plugin_toggles_live() {
    let mut host = test_host_with_all_plugins("/workspace");
    host.dispatch_command("settings.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // Font size: default 14 -> +1 = 15, clamped 10..=28
    let font_idx = item_index(&host, "font_size");
    host.dispatch_command("settings.select_index", &[font_idx.to_string()], 11)
        .unwrap_or_else(|e| panic!("select font_size: {e}"));
    host.dispatch_command("settings.adjust", &["1".to_owned()], 12)
        .unwrap_or_else(|e| panic!("adjust font_size: {e}"));
    assert_eq!(UiSettings::from_config(host.config()).font_size_px(), 15);

    // Line height: default 1.25 -> +1 = 1.30
    let lh_idx = item_index(&host, "line_height");
    host.dispatch_command("settings.select_index", &[lh_idx.to_string()], 13)
        .unwrap_or_else(|e| panic!("select line_height: {e}"));
    host.dispatch_command("settings.adjust", &["1".to_owned()], 14)
        .unwrap_or_else(|e| panic!("adjust line_height: {e}"));
    assert_eq!(
        UiSettings::from_config(host.config()).line_height_hundredths(),
        130
    );

    // Floating opacity: default 0.90 -> -2 = 0.80
    let op_idx = item_index(&host, "floating_opacity");
    host.dispatch_command("settings.select_index", &[op_idx.to_string()], 15)
        .unwrap_or_else(|e| panic!("select opacity: {e}"));
    host.dispatch_command("settings.adjust", &["-2".to_owned()], 16)
        .unwrap_or_else(|e| panic!("adjust opacity: {e}"));
    assert_eq!(
        UiSettings::from_config(host.config()).floating_opacity_hundredths(),
        80
    );

    // Backdrop blur: default true -> toggle false
    let blur_idx = item_index(&host, "backdrop_blur");
    host.dispatch_command("settings.select_index", &[blur_idx.to_string()], 17)
        .unwrap_or_else(|e| panic!("select blur: {e}"));
    host.dispatch_command("settings.activate", &[], 18)
        .unwrap_or_else(|e| panic!("toggle blur: {e}"));
    assert!(!UiSettings::from_config(host.config()).backdrop_blur);

    // Soft wrap -> updates active viewport immediately
    let wrap_idx = item_index(&host, "soft_wrap");
    host.dispatch_command("settings.select_index", &[wrap_idx.to_string()], 19)
        .unwrap_or_else(|e| panic!("select wrap: {e}"));
    host.dispatch_command("settings.activate", &[], 20)
        .unwrap_or_else(|e| panic!("toggle wrap: {e}"));
    assert!(
        host.workspace()
            .active_view()
            .is_some_and(|v| v.viewport.soft_wrap)
    );

    // Scrolloff -> 5
    let so_idx = item_index(&host, "scrolloff");
    host.dispatch_command("settings.select_index", &[so_idx.to_string()], 21)
        .unwrap_or_else(|e| panic!("select scrolloff: {e}"));
    host.dispatch_command("settings.adjust", &["5".to_owned()], 22)
        .unwrap_or_else(|e| panic!("adjust scrolloff: {e}"));
    assert_eq!(
        host.workspace().active_view().map(|v| v.viewport.scrolloff),
        Some(5)
    );

    // Relativenumber -> true
    let rnu_idx = item_index(&host, "relativenumber");
    host.dispatch_command("settings.select_index", &[rnu_idx.to_string()], 23)
        .unwrap_or_else(|e| panic!("select rnu: {e}"));
    host.dispatch_command("settings.activate", &[], 24)
        .unwrap_or_else(|e| panic!("toggle rnu: {e}"));
    assert!(
        host.workspace()
            .active_view()
            .is_some_and(|v| v.viewport.relativenumber)
    );

    // Plugin toggle: disable picker, enable mode_touch
    let picker_idx = item_index(&host, "plugin.picker");
    host.dispatch_command("settings.select_index", &[picker_idx.to_string()], 25)
        .unwrap_or_else(|e| panic!("select picker: {e}"));
    host.dispatch_command("settings.activate", &[], 26)
        .unwrap_or_else(|e| panic!("toggle picker: {e}"));
    assert_eq!(host.is_plugin_enabled("picker"), Some(false));
    assert!(
        host.config()
            .disabled_plugins
            .contains(&"picker".to_owned())
    );

    let touch_idx = item_index(&host, "plugin.mode_touch");
    host.dispatch_command("settings.select_index", &[touch_idx.to_string()], 27)
        .unwrap_or_else(|e| panic!("select mode_touch: {e}"));
    host.dispatch_command("settings.activate", &[], 28)
        .unwrap_or_else(|e| panic!("toggle mode_touch: {e}"));
    assert_eq!(host.is_plugin_enabled("mode_touch"), Some(true));
    assert!(
        host.config()
            .enabled_plugins
            .contains(&"mode_touch".to_owned())
    );
}

#[test]
fn settings_save_creates_and_updates_slimvim_toml_via_write_cas() {
    let mut host = test_host_with_all_plugins("/workspace");
    host.dispatch_command("settings.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // Change colorscheme to tokyonight-night, soft_wrap = true, scrolloff = 4, relativenumber = true
    host.dispatch_command("settings.adjust", &["1".to_owned()], 11)
        .unwrap_or_else(|e| panic!("colorscheme: {e}"));
    let wrap_idx = item_index(&host, "soft_wrap");
    host.dispatch_command("settings.select_index", &[wrap_idx.to_string()], 12)
        .unwrap_or_else(|e| panic!("select wrap: {e}"));
    host.dispatch_command("settings.activate", &[], 13)
        .unwrap_or_else(|e| panic!("toggle wrap: {e}"));
    let so_idx = item_index(&host, "scrolloff");
    host.dispatch_command("settings.select_index", &[so_idx.to_string()], 14)
        .unwrap_or_else(|e| panic!("select so: {e}"));
    host.dispatch_command("settings.adjust", &["4".to_owned()], 15)
        .unwrap_or_else(|e| panic!("adjust so: {e}"));
    let rnu_idx = item_index(&host, "relativenumber");
    host.dispatch_command("settings.select_index", &[rnu_idx.to_string()], 16)
        .unwrap_or_else(|e| panic!("select rnu: {e}"));
    host.dispatch_command("settings.activate", &[], 17)
        .unwrap_or_else(|e| panic!("toggle rnu: {e}"));

    // Trigger save via `s` key
    host.dispatch_intent(EditIntent::KeyChord(char_chord('s')), 18)
        .unwrap_or_else(|e| panic!("s: {e}"));

    let (read_id, read_req) = pop_request(&mut host);
    assert_eq!(
        read_req,
        SystemRequest::Read {
            uri: file_uri("/workspace/.slimvim.toml")
        }
    );

    // Case 1: `.slimvim.toml` does not exist yet -> NotFound triggers WriteCas with expected_base: None
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::NotFound,
                message: "not found".to_owned(),
                retryable: false,
            }),
        ),
        19,
    )
    .unwrap_or_else(|e| panic!("read NotFound: {e}"));

    let (write_id, write_req) = pop_request(&mut host);
    let SystemRequest::WriteCas {
        uri,
        expected_base,
        content,
    } = write_req
    else {
        panic!("expected WriteCas");
    };
    assert_eq!(uri, file_uri("/workspace/.slimvim.toml"));
    assert_eq!(expected_base, None);

    // Saved TOML must parse cleanly back into ConfigFile
    let parsed: ConfigFile =
        parse_config_toml(&content).unwrap_or_else(|e| panic!("parse_config_toml: {e}"));
    assert_eq!(parsed.theme.name, "tokyonight-night");
    let ui = UiSettings::from_config(&parsed);
    assert!(ui.soft_wrap);
    assert_eq!(ui.scrolloff, 4);
    assert!(ui.relativenumber);

    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(write_id),
            SystemResponse::WriteCasOk {
                uri: file_uri("/workspace/.slimvim.toml"),
                base_revision: BaseRevision::new(content.len() as u64, "rev-1"),
                metadata: FileMetadata {
                    uri: file_uri("/workspace/.slimvim.toml"),
                    byte_len: content.len() as u64,
                    modified_unix_ms: None,
                    base_revision: Some(BaseRevision::new(content.len() as u64, "rev-1")),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        20,
    )
    .unwrap_or_else(|e| panic!("WriteCasOk: {e}"));
    assert_eq!(
        host.status_message(),
        Some("Settings saved to .slimvim.toml")
    );

    // Case 2: `.slimvim.toml` already exists -> Read returns BaseRevision and WriteCas passes expected_base: Some(rev)
    host.dispatch_command("settings.save", &[], 21)
        .unwrap_or_else(|e| panic!("save 2: {e}"));
    let (read_id2, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id2),
            SystemResponse::Read {
                uri: file_uri("/workspace/.slimvim.toml"),
                content: content.clone(),
                base_revision: BaseRevision::new(content.len() as u64, "rev-1"),
                metadata: FileMetadata {
                    uri: file_uri("/workspace/.slimvim.toml"),
                    byte_len: content.len() as u64,
                    modified_unix_ms: None,
                    base_revision: Some(BaseRevision::new(content.len() as u64, "rev-1")),
                    is_dir: false,
                    readonly: false,
                },
            },
        ),
        22,
    )
    .unwrap_or_else(|e| panic!("read ok: {e}"));

    let (_, write_req2) = pop_request(&mut host);
    let SystemRequest::WriteCas {
        expected_base: base2,
        ..
    } = write_req2
    else {
        panic!("expected WriteCas 2");
    };
    assert_eq!(base2, Some(BaseRevision::new(content.len() as u64, "rev-1")));
}

#[test]
fn settings_adjust_handles_extreme_isize_deltas_without_overflow() {
    let mut host = test_host_with_all_plugins("/workspace");
    host.dispatch_command("settings.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));

    for (id, expected_max, expected_min) in [
        ("font_size", 28_i64, 10_i64),
        ("line_height", 200_i64, 100_i64),
        ("floating_opacity", 100_i64, 40_i64),
        ("scrolloff", 20_i64, 0_i64),
    ] {
        let idx = item_index(&host, id);
        host.dispatch_command("settings.select_index", &[idx.to_string()], 11)
            .unwrap_or_else(|e| panic!("select {id}: {e}"));
        host.dispatch_command("settings.adjust", &[isize::MAX.to_string()], 12)
            .unwrap_or_else(|e| panic!("max {id}: {e}"));
        let ui_max = UiSettings::from_config(host.config());
        let actual_max = match id {
            "font_size" => i64::from(ui_max.font_size_px()),
            "line_height" => i64::from(ui_max.line_height_hundredths()),
            "floating_opacity" => i64::from(ui_max.floating_opacity_hundredths()),
            "scrolloff" => i64::try_from(ui_max.scrolloff).unwrap_or(-1),
            _ => -1,
        };
        assert_eq!(actual_max, expected_max, "max clamp for {id}");

        host.dispatch_command("settings.adjust", &[isize::MIN.to_string()], 13)
            .unwrap_or_else(|e| panic!("min {id}: {e}"));
        let ui_min = UiSettings::from_config(host.config());
        let actual_min = match id {
            "font_size" => i64::from(ui_min.font_size_px()),
            "line_height" => i64::from(ui_min.line_height_hundredths()),
            "floating_opacity" => i64::from(ui_min.floating_opacity_hundredths()),
            "scrolloff" => i64::try_from(ui_min.scrolloff).unwrap_or(-1),
            _ => -1,
        };
        assert_eq!(actual_min, expected_min, "min clamp for {id}");
    }
}

#[test]
fn settings_save_reports_write_cas_conflict_and_system_errors() {
    use slimvim_protocol::ConflictInfo;

    let mut host = test_host_with_all_plugins("/workspace");
    host.dispatch_command("settings.open", &[], 10)
        .unwrap_or_else(|e| panic!("open: {e}"));

    // 1. Read failure (non-NotFound) surfaces Settings read failed
    host.dispatch_command("settings.save", &[], 11)
        .unwrap_or_else(|e| panic!("save 1: {e}"));
    let (read_id_err, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id_err),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::PermissionDenied,
                message: "read denied".to_owned(),
                retryable: false,
            }),
        ),
        12,
    )
    .unwrap_or_else(|e| panic!("read err: {e}"));
    assert_eq!(
        host.status_message(),
        Some("Settings read failed: read denied")
    );
    assert!(host.drain_system_requests().is_empty());

    // 2. WriteCasConflict surfaces Settings save conflict
    host.dispatch_command("settings.save", &[], 20)
        .unwrap_or_else(|e| panic!("save 2: {e}"));
    let (read_id_2, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id_2),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::NotFound,
                message: "missing".to_owned(),
                retryable: false,
            }),
        ),
        21,
    )
    .unwrap_or_else(|e| panic!("read NotFound 2: {e}"));
    let (write_id_2, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(write_id_2),
            SystemResponse::WriteCasConflict(ConflictInfo {
                uri: file_uri("/workspace/.slimvim.toml"),
                expected_base: None,
                current_base: Some(BaseRevision::new(10, "rev-disk")),
                exists: true,
                message: "stale revision".to_owned(),
            }),
        ),
        22,
    )
    .unwrap_or_else(|e| panic!("WriteCasConflict: {e}"));
    assert_eq!(
        host.status_message(),
        Some("Settings save conflict: stale revision")
    );
    // ConflictPlugin may enqueue its own Read on WriteCasConflict; drain before step 3.
    let _ = host.drain_system_requests();

    // 3. WriteCas Error surfaces Settings save failed
    host.dispatch_command("settings.save", &[], 30)
        .unwrap_or_else(|e| panic!("save 3: {e}"));
    let (read_id_3, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(read_id_3),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::NotFound,
                message: "missing".to_owned(),
                retryable: false,
            }),
        ),
        31,
    )
    .unwrap_or_else(|e| panic!("read NotFound 3: {e}"));
    let (write_id_3, _) = pop_request(&mut host);
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(write_id_3),
            SystemResponse::Error(ProtocolError {
                code: ErrorCode::PermissionDenied,
                message: "write denied".to_owned(),
                retryable: false,
            }),
        ),
        32,
    )
    .unwrap_or_else(|e| panic!("write err: {e}"));
    assert_eq!(
        host.status_message(),
        Some("Settings save failed: write denied")
    );
}

#[test]
fn settings_root_slash_config_file_uri_and_live_viewport_sync() {
    let mut ws = Workspace::new();
    ws.open_buffer(
        file_uri("/main.rs"),
        "fn main() {}\n",
        Some(BaseRevision::new(13, "sha-main")),
        None,
    )
    .unwrap_or_else(|e| panic!("open buffer: {e}"));

    let mut host = HostBootstrap::new(ws);
    host.register_plugin(Box::new(ModeVimPlugin::new()), 0)
        .unwrap_or_else(|e| panic!("mode_vim: {e}"));
    host.register_plugin(
        Box::new(SettingsPlugin::new().with_root_uri(file_uri("/"))),
        0,
    )
    .unwrap_or_else(|e| panic!("settings: {e}"));

    // 1. `file:///` root yields `file:///.slimvim.toml`
    host.dispatch_command("settings.save", &[], 10)
        .unwrap_or_else(|e| panic!("save: {e}"));
    let (_, read_req) = pop_request(&mut host);
    assert_eq!(
        read_req,
        SystemRequest::Read {
            uri: Uri::parse("file:///.slimvim.toml").unwrap_or_else(|e| panic!("uri: {e}")),
        }
    );

    // 2. When `plugin_settings["ui"]` already exists, `:set wrap` and `:set rnu` still sync into `settings.open`
    let mut cfg = ConfigFile::default();
    cfg.plugin_settings.insert(
        "ui".to_owned(),
        serde_json::json!({
            "font_size": 16,
            "soft_wrap": false,
            "scrolloff": 0,
            "relativenumber": false,
        }),
    );
    host.apply_config(cfg, 20)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    host.dispatch_command("vim.ex", &["set wrap".to_owned()], 30)
        .unwrap_or_else(|e| panic!("set wrap: {e}"));
    assert!(
        host.workspace()
            .active_view()
            .is_some_and(|v| v.viewport.soft_wrap)
    );

    host.dispatch_command("settings.open", &[], 40)
        .unwrap_or_else(|e| panic!("settings.open: {e}"));
    let ov = host.active_overlay().unwrap_or_else(|| panic!("overlay"));
    let wrap_detail = ov
        .items
        .iter()
        .find(|i| i.id == "soft_wrap")
        .and_then(|i| i.detail.as_deref());
    assert_eq!(wrap_detail, Some("on"));
}
