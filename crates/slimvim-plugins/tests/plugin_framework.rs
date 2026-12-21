#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_core::{
    CoreError, EditIntent, EditOrigin, KeyChord, KeyCode, KeyModifiers, SplitDirection, TextIntent,
    Transaction, TransactionReceipt, ViewId, Workspace,
};
use slimvim_plugins::{
    ChordOutcome, ConfigCache, ConfigError, FocusTarget, HostBootstrap, HostError, KeymapEntry,
    KeymapError, KeymapResolver, KeymapSource, MemoryConfigCache, OverlayItem, OverlayKind,
    OverlaySpec, PendingOperatorSpec, Plugin, PluginContext, PluginDispatch, ResolvedTheme,
    RgbaColor, ThemeError, TimeoutEvent, ViewAction, parse_config_auto, parse_config_json,
    parse_config_or_default, parse_config_toml, parse_key_sequence,
};
use slimvim_protocol::{
    ConfigFile, KeymapBinding, RequestId, SystemRequest, SystemResponse, SystemResponseEnvelope,
    ThemeAppearance, ThemeTokens, Uri,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

fn chord_char(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers::default(),
    }
}

fn chord_ctrl(c: char) -> KeyChord {
    KeyChord {
        key: KeyCode::Char(c),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    }
}

fn test_workspace() -> Workspace {
    let mut ws = Workspace::new();
    let uri = Uri::mem("test/buffer.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    ws.open_buffer(uri, "hello", None, None)
        .unwrap_or_else(|e| panic!("open: {e}"));
    ws
}

#[derive(Default)]
struct ProbeLog {
    events: Vec<String>,
    observed_settings: Vec<Option<serde_json::Value>>,
    tx_revisions: Vec<u64>,
    focus_transitions: Vec<(FocusTarget, FocusTarget)>,
    timeouts: Vec<TimeoutEvent>,
    system_responses: Vec<String>,
}

struct RecordingPlugin {
    id: &'static str,
    default_enabled: bool,
    log: Rc<RefCell<ProbeLog>>,
    keymaps: Vec<KeymapBinding>,
}

impl RecordingPlugin {
    fn new(id: &'static str, default_enabled: bool, log: Rc<RefCell<ProbeLog>>) -> Self {
        Self {
            id,
            default_enabled,
            log,
            keymaps: Vec::new(),
        }
    }

    fn with_keymaps(mut self, keymaps: Vec<KeymapBinding>) -> Self {
        self.keymaps = keymaps;
        self
    }
}

impl Plugin for RecordingPlugin {
    fn id(&self) -> &'static str {
        self.id
    }

    fn default_enabled(&self) -> bool {
        self.default_enabled
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        self.keymaps.clone()
    }

    fn on_register(&mut self, _ctx: &mut PluginContext<'_>) {
        self.log
            .borrow_mut()
            .events
            .push(format!("{}:register", self.id));
    }

    fn on_enable(&mut self, _ctx: &mut PluginContext<'_>) {
        self.log
            .borrow_mut()
            .events
            .push(format!("{}:enable", self.id));
    }

    fn on_disable(&mut self, _ctx: &mut PluginContext<'_>) {
        self.log
            .borrow_mut()
            .events
            .push(format!("{}:disable", self.id));
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        _ctx: &mut PluginContext<'_>,
    ) {
        let mut log = self.log.borrow_mut();
        log.events.push(format!("{}:config", self.id));
        log.observed_settings.push(settings.cloned());
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match intent {
            EditIntent::Text(TextIntent::Insert { text }) if text == "!" => {
                if let Some(buf) = ctx.active_buffer() {
                    let before_text = buf.text();
                    let view_id = ctx.active_view().map(|v| v.id);
                    let mut builder = Transaction::builder(buf.id())
                        .origin(EditOrigin::Plugin(self.id.to_owned()))
                        .replace(buf.len_bytes(), buf.len_bytes(), text.as_str());
                    if let Some(vid) = view_id {
                        builder = builder.target_view(vid);
                    }
                    ctx.queue_transaction(builder.build());
                    // Crucial invariant: buffer is NOT mutated inside handle_intent.
                    assert_eq!(ctx.active_buffer().map(|b| b.text()), Some(before_text));
                    self.log
                        .borrow_mut()
                        .events
                        .push(format!("{}:queued_insert", self.id));
                    return PluginDispatch::Handled;
                }
                PluginDispatch::Pass
            }
            EditIntent::KeyChord(chord) if *chord == chord_char('o') => {
                ctx.set_pending_operator(Some(PendingOperatorSpec {
                    operator: "delete".to_owned(),
                    count: Some(2),
                    register: Some('a'),
                }));
                PluginDispatch::Pending
            }
            EditIntent::KeyChord(chord) if *chord == chord_char(':') => {
                ctx.set_overlay(OverlaySpec {
                    id: "cmdline".to_owned(),
                    kind: OverlayKind::CommandLine,
                    title: "Command".to_owned(),
                    prompt: ":".to_owned(),
                    input: String::new(),
                    items: Vec::new(),
                    selected_index: 0,
                    captures_focus: true,
                });
                PluginDispatch::Handled
            }
            _ => {
                self.log
                    .borrow_mut()
                    .events
                    .push(format!("{}:intent_pass", self.id));
                PluginDispatch::Pass
            }
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        self.log
            .borrow_mut()
            .events
            .push(format!("{}:cmd:{name}:{}", self.id, args.join(",")));
        match name {
            "split_vert" => {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: None,
                    direction: SplitDirection::Vertical,
                    buffer_id: None,
                });
                PluginDispatch::Handled
            }
            "undo" => {
                ctx.queue_view_action(ViewAction::Undo(None));
                PluginDispatch::Handled
            }
            "redo" => {
                ctx.queue_view_action(ViewAction::Redo(None));
                PluginDispatch::Handled
            }
            "fetch_config" => {
                let id = ctx.send_system_request(SystemRequest::GetConfig);
                ctx.set_status_message(Some(format!("requested:{id:?}")));
                PluginDispatch::Handled
            }
            "custom_user_action" | "plugin_default_action" | "overlay_action" => {
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn on_transaction(&mut self, receipt: &TransactionReceipt, _ctx: &mut PluginContext<'_>) {
        self.log.borrow_mut().tx_revisions.push(receipt.to_rev.as_u64());
    }

    fn on_system_response(
        &mut self,
        _id: Option<&RequestId>,
        response: &SystemResponse,
        _ctx: &mut PluginContext<'_>,
    ) {
        self.log
            .borrow_mut()
            .system_responses
            .push(format!("{response:?}"));
    }

    fn on_focus_change(
        &mut self,
        previous: &FocusTarget,
        current: &FocusTarget,
        _ctx: &mut PluginContext<'_>,
    ) {
        self.log
            .borrow_mut()
            .focus_transitions
            .push((previous.clone(), current.clone()));
    }

    fn on_timeout(&mut self, event: &TimeoutEvent, _ctx: &mut PluginContext<'_>) {
        self.log.borrow_mut().timeouts.push(event.clone());
    }
}

struct OverlayFirstPlugin {
    id: &'static str,
    overlay_id: &'static str,
    captured_inputs: Rc<RefCell<Vec<String>>>,
}

impl Plugin for OverlayFirstPlugin {
    fn id(&self) -> &'static str {
        self.id
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match (ctx.focus_target(), intent) {
            (FocusTarget::Overlay(active), EditIntent::KeyChord(chord))
                if active == self.overlay_id =>
            {
                if chord.key == KeyCode::Escape {
                    ctx.clear_overlay();
                    return PluginDispatch::Handled;
                }
                if let KeyCode::Char(c) = chord.key {
                    self.captured_inputs.borrow_mut().push(c.to_string());
                    return PluginDispatch::Handled;
                }
                PluginDispatch::Pass
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        _args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if name == "open_picker" {
            ctx.set_overlay(OverlaySpec {
                id: self.overlay_id.to_owned(),
                kind: OverlayKind::Picker,
                title: "Files".to_owned(),
                prompt: "> ".to_owned(),
                input: String::new(),
                items: vec![OverlayItem {
                    id: "1".to_owned(),
                    label: "src/lib.rs".to_owned(),
                    detail: None,
                }],
                selected_index: 0,
                captures_focus: true,
            });
            return PluginDispatch::Handled;
        }
        PluginDispatch::Pass
    }
}

#[test]
fn plugin_registration_toggling_settings_and_transaction_commit_boundary() {
    let mut host = HostBootstrap::new(test_workspace());
    let log_a = Rc::new(RefCell::new(ProbeLog::default()));
    let log_b = Rc::new(RefCell::new(ProbeLog::default()));

    host.register_plugin(
        Box::new(RecordingPlugin::new("alpha", true, Rc::clone(&log_a))),
        0,
    )
    .unwrap_or_else(|e| panic!("register alpha: {e}"));
    host.register_plugin(
        Box::new(RecordingPlugin::new("beta", false, Rc::clone(&log_b))),
        0,
    )
    .unwrap_or_else(|e| panic!("register beta: {e}"));

    assert_eq!(host.is_plugin_enabled("alpha"), Some(true));
    assert_eq!(host.is_plugin_enabled("beta"), Some(false));
    assert_eq!(
        host.register_plugin(
            Box::new(RecordingPlugin::new("alpha", true, Rc::clone(&log_a))),
            0,
        ),
        Err(HostError::DuplicatePlugin("alpha".to_owned()))
    );

    // Apply config enabling beta, disabling alpha, and passing settings.
    let mut settings = serde_json::Map::new();
    settings.insert("beta".to_owned(), serde_json::json!({ "max_items": 25 }));
    let cfg = ConfigFile {
        enabled_plugins: vec!["beta".to_owned()],
        disabled_plugins: vec!["alpha".to_owned()],
        plugin_settings: settings,
        ..ConfigFile::default()
    };
    host.apply_config(cfg, 10)
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    assert_eq!(host.is_plugin_enabled("alpha"), Some(false));
    assert_eq!(host.is_plugin_enabled("beta"), Some(true));
    assert!(log_a.borrow().events.iter().any(|e| e == "alpha:disable"));
    assert!(log_b.borrow().events.iter().any(|e| e == "beta:enable"));
    assert_eq!(
        log_b.borrow().observed_settings.last().cloned().flatten(),
        Some(serde_json::json!({ "max_items": 25 }))
    );

    // Disabled alpha ignores intents; enabled beta queues transaction committed by HostBootstrap.
    let report = host
        .dispatch_intent(
            EditIntent::Text(TextIntent::Insert {
                text: "!".to_owned(),
            }),
            20,
        )
        .unwrap_or_else(|e| panic!("dispatch: {e}"));

    assert_eq!(report.dispatch, PluginDispatch::Handled);
    assert_eq!(report.transactions.len(), 1);
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text()),
        Some("hello!".to_owned())
    );
    assert_eq!(log_b.borrow().tx_revisions, vec![1]);
    assert!(log_a.borrow().tx_revisions.is_empty());

    // ViewActions (split, undo, redo) run through HostBootstrap commit boundary.
    host.dispatch_command("split_vert", &[], 30)
        .unwrap_or_else(|e| panic!("split: {e}"));
    let mut leaves = Vec::new();
    if let Some(root) = host.workspace().root_split() {
        root.collect_leaves(&mut leaves);
    }
    assert_eq!(leaves.len(), 2);

    host.dispatch_command("undo", &[], 40)
        .unwrap_or_else(|e| panic!("undo: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text()),
        Some("hello".to_owned())
    );

    host.dispatch_command("redo", &[], 50)
        .unwrap_or_else(|e| panic!("redo: {e}"));
    assert_eq!(
        host.workspace()
            .active_view()
            .and_then(|v| host.workspace().buffer(v.buffer_id))
            .map(|b| b.text()),
        Some("hello!".to_owned())
    );

    // Runtime toggle + SystemRequest/Config response integration.
    host.enable_plugin("alpha", 60)
        .unwrap_or_else(|e| panic!("enable alpha: {e}"));
    assert_eq!(host.is_plugin_enabled("alpha"), Some(true));
    host.dispatch_command("fetch_config", &[], 70)
        .unwrap_or_else(|e| panic!("fetch_config: {e}"));
    let outbound = host.drain_system_requests();
    assert_eq!(outbound.len(), 1);
    assert_eq!(
        outbound.first().map(|e| &e.request),
        Some(&SystemRequest::GetConfig)
    );

    let remote_cfg = ConfigFile {
        disabled_plugins: vec!["beta".to_owned()],
        ..ConfigFile::default()
    };
    host.handle_system_response(
        SystemResponseEnvelope::new(
            Some(RequestId::Number(1)),
            SystemResponse::Config(Box::new(remote_cfg)),
        ),
        80,
    )
    .unwrap_or_else(|e| panic!("handle_system_response: {e}"));
    assert_eq!(host.is_plugin_enabled("beta"), Some(false));
    assert!(!log_a.borrow().system_responses.is_empty());
}

#[test]
fn config_parses_toml_and_json_rejects_malformed_falls_back_and_caches() {
    let toml_cfg = r##"
version = 1
enabled_plugins = ["mode_vim", "lsp_client"]
disabled_plugins = ["mode_touch"]

[plugin_settings.mode_vim]
relative_numbers = true

[[keymaps]]
mode = "normal"
sequence = "<Space> f f"
command = "picker.files"
args = ["cwd"]

[theme]
name = "night"
appearance = "dark"
foreground = "#d8dee9"
[theme.syntax]
keyword = "#81a1c1"
"##;

    let parsed_toml = parse_config_toml(toml_cfg)
        .unwrap_or_else(|e| panic!("toml parse failed: {e}"));
    assert_eq!(parsed_toml.version, 1);
    assert_eq!(parsed_toml.enabled_plugins, vec!["mode_vim", "lsp_client"]);
    assert_eq!(parsed_toml.disabled_plugins, vec!["mode_touch"]);
    assert_eq!(
        parsed_toml.plugin_settings.get("mode_vim"),
        Some(&serde_json::json!({ "relative_numbers": true }))
    );
    assert_eq!(parsed_toml.keymaps.len(), 1);
    assert_eq!(parsed_toml.theme.name, "night");
    // Unspecified fields keep ConfigFile::default() values.
    assert_eq!(parsed_toml.max_file_bytes, ConfigFile::default().max_file_bytes);

    let json_cfg = r##"{
      "enabled_plugins": ["mode_touch"],
      "keymaps": [{ "mode": "normal", "sequence": "jk", "command": "escape" }],
      "theme": { "appearance": "light", "background": "#fff", "foreground": "#111111" }
    }"##;
    let parsed_json = parse_config_json(json_cfg)
        .unwrap_or_else(|e| panic!("json parse failed: {e}"));
    assert_eq!(parsed_json.enabled_plugins, vec!["mode_touch"]);
    assert_eq!(parsed_json.theme.appearance, ThemeAppearance::Light);
    assert_eq!(parsed_json.theme.background, "#fff");

    // Auto-detection parses both TOML and JSON.
    assert_eq!(
        parse_config_auto(json_cfg).unwrap_or_else(|e| panic!("auto json: {e}")),
        parsed_json
    );
    assert_eq!(
        parse_config_auto(toml_cfg).unwrap_or_else(|e| panic!("auto toml: {e}")),
        parsed_toml
    );

    // Malformed configs and invalid versions/themes/keymaps are rejected cleanly.
    assert!(matches!(
        parse_config_toml("version = 99"),
        Err(ConfigError::UnsupportedVersion(99))
    ));
    assert!(matches!(
        parse_config_toml("[theme]\nforeground = \"not-hex\""),
        Err(ConfigError::InvalidTheme(_))
    ));
    assert!(matches!(
        parse_config_json("{ bad json"),
        Err(ConfigError::Json(_))
    ));
    assert!(matches!(
        parse_config_toml("[[keymaps]]\nmode = \"normal\"\nsequence = \"<Unclosed\"\ncommand = \"x\""),
        Err(ConfigError::InvalidKeymap { .. })
    ));

    // Default fallback returns ConfigFile::default() plus structured error.
    let (fallback, err) = parse_config_or_default("{ broken");
    assert_eq!(fallback, ConfigFile::default());
    assert!(err.is_some());

    // ConfigCache round-trip hydration.
    let mut cache = MemoryConfigCache::new();
    assert_eq!(cache.load().unwrap_or_else(|e| panic!("load: {e}")), None);
    cache
        .save(&parsed_toml)
        .unwrap_or_else(|e| panic!("save: {e}"));
    assert_eq!(
        cache.load().unwrap_or_else(|e| panic!("reload: {e}")),
        Some(parsed_toml)
    );
    cache.clear().unwrap_or_else(|e| panic!("clear: {e}"));
    assert_eq!(cache.load().unwrap_or_else(|e| panic!("cleared: {e}")), None);
}

#[test]
fn keymap_parsing_precedence_chords_and_deterministic_timeouts() {
    let seq = parse_key_sequence("<Space> f f")
        .unwrap_or_else(|e| panic!("parse space ff: {e}"));
    assert_eq!(seq, vec![chord_char(' '), chord_char('f'), chord_char('f')]);

    let unspaced = parse_key_sequence("jk").unwrap_or_else(|e| panic!("parse jk: {e}"));
    assert_eq!(unspaced, vec![chord_char('j'), chord_char('k')]);

    let ctrl_w = parse_key_sequence("<C-w> v").unwrap_or_else(|e| panic!("parse C-w v: {e}"));
    assert_eq!(ctrl_w, vec![chord_ctrl('w'), chord_char('v')]);

    assert!(matches!(
        parse_key_sequence(""),
        Err(KeymapError::EmptySequence)
    ));
    assert!(matches!(
        parse_key_sequence("<C-w"),
        Err(KeymapError::UnclosedBracket(_))
    ));

    // Precedence: User ConfigFile::keymaps overrides plugin defaults.
    let mut resolver = KeymapResolver::new(500);
    resolver.set_entries(vec![
        KeymapEntry {
            source: KeymapSource::Plugin {
                plugin_id: "mode_vim".to_owned(),
            },
            mode: "normal".to_owned(),
            sequence: parse_key_sequence("g g").unwrap_or_else(|e| panic!("gg: {e}")),
            command: "plugin_default_action".to_owned(),
            args: Vec::new(),
        },
        KeymapEntry {
            source: KeymapSource::User,
            mode: "normal".to_owned(),
            sequence: parse_key_sequence("g g").unwrap_or_else(|e| panic!("gg: {e}")),
            command: "custom_user_action".to_owned(),
            args: vec!["top".to_owned()],
        },
        KeymapEntry {
            source: KeymapSource::Plugin {
                plugin_id: "mode_vim".to_owned(),
            },
            mode: "normal".to_owned(),
            sequence: parse_key_sequence("g").unwrap_or_else(|e| panic!("g: {e}")),
            command: "g_fallback".to_owned(),
            args: Vec::new(),
        },
        KeymapEntry {
            source: KeymapSource::Plugin {
                plugin_id: "picker".to_owned(),
            },
            mode: "normal".to_owned(),
            sequence: parse_key_sequence("<Space> f f").unwrap_or_else(|e| panic!("sff: {e}")),
            command: "open_picker".to_owned(),
            args: Vec::new(),
        },
    ]);

    let focus = FocusTarget::None;

    // Ambiguous prefix 'g' buffers while 'g g' is possible.
    let first_g = resolver.resolve_key("normal", &focus, chord_char('g'), 100);
    assert_eq!(
        first_g,
        ChordOutcome::Pending {
            sequence: vec![chord_char('g')]
        }
    );

    // Completing 'g' before timeout resolves user override over plugin default.
    let second_g = resolver.resolve_key("normal", &focus, chord_char('g'), 200);
    assert_eq!(
        second_g,
        ChordOutcome::Matched(slimvim_plugins::ResolvedBinding {
            command: "custom_user_action".to_owned(),
            args: vec!["top".to_owned()],
            source: KeymapSource::User,
        })
    );

    // Timeout expiration flushes fallback for exact-prefix 'g'.
    assert_eq!(
        resolver.resolve_key("normal", &focus, chord_char('g'), 1000),
        ChordOutcome::Pending {
            sequence: vec![chord_char('g')]
        }
    );
    assert_eq!(resolver.tick("normal", &focus, 1499), None);
    let timed_out = resolver.tick("normal", &focus, 1500);
    assert!(matches!(
        timed_out,
        Some(ChordOutcome::TimedOut {
            fallback: Some(ref b),
            ..
        }) if b.command == "g_fallback"
    ));

    // Timeout expiration cancels prefix-only '<Space>' with no fallback.
    assert_eq!(
        resolver.resolve_key("normal", &focus, chord_char(' '), 2000),
        ChordOutcome::Pending {
            sequence: vec![chord_char(' ')]
        }
    );
    let space_timeout = resolver.tick("normal", &focus, 2500);
    assert!(matches!(
        space_timeout,
        Some(ChordOutcome::TimedOut {
            fallback: None,
            ..
        })
    ));

    // HostBootstrap deterministic pending-operator timeout.
    let mut host = HostBootstrap::new(test_workspace());
    host.keymap_resolver_mut().set_timeout_ms(300);
    let log = Rc::new(RefCell::new(ProbeLog::default()));
    host.register_plugin(
        Box::new(RecordingPlugin::new("vim", true, Rc::clone(&log))),
        0,
    )
    .unwrap_or_else(|e| panic!("register: {e}"));

    let pending_op = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('o')), 1000)
        .unwrap_or_else(|e| panic!("pending op: {e}"));
    assert_eq!(pending_op.dispatch, PluginDispatch::Pending);
    assert!(
        host.tick_timeouts(1299)
            .unwrap_or_else(|e| panic!("tick: {e}"))
            .is_none()
    );
    let expired = host
        .tick_timeouts(1300)
        .unwrap_or_else(|e| panic!("tick expire: {e}"));
    assert!(matches!(
        expired,
        Some(TimeoutEvent {
            expired_operator: Some(ref op),
            ..
        }) if op.operator == "delete" && op.count == Some(2) && op.register == Some('a')
    ));
    assert_eq!(log.borrow().timeouts.len(), 1);
}

#[test]
fn focus_routing_delivers_to_overlay_and_commandline_before_buffer_plugins() {
    let mut host = HostBootstrap::new(test_workspace());
    let buffer_log = Rc::new(RefCell::new(ProbeLog::default()));
    let captured_inputs = Rc::new(RefCell::new(Vec::new()));

    // Register buffer plugin FIRST, overlay plugin SECOND.
    host.register_plugin(
        Box::new(
            RecordingPlugin::new("buffer_vim", true, Rc::clone(&buffer_log)).with_keymaps(vec![
                KeymapBinding {
                    mode: "normal".to_owned(),
                    sequence: "g g".to_owned(),
                    command: "plugin_default_action".to_owned(),
                    args: Vec::new(),
                },
            ]),
        ),
        0,
    )
    .unwrap_or_else(|e| panic!("register buffer_vim: {e}"));

    host.register_plugin(
        Box::new(OverlayFirstPlugin {
            id: "picker",
            overlay_id: "files_picker",
            captured_inputs: Rc::clone(&captured_inputs),
        }),
        0,
    )
    .unwrap_or_else(|e| panic!("register picker: {e}"));

    // Base focus is BufferView.
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));

    // Open overlay -> FocusTarget switches to Overlay("files_picker").
    host.dispatch_command("open_picker", &[], 10)
        .unwrap_or_else(|e| panic!("open_picker: {e}"));
    assert_eq!(
        host.focus_target(),
        &FocusTarget::Overlay("files_picker".to_owned())
    );
    assert_eq!(buffer_log.borrow().focus_transitions.len(), 1);

    // Typing 'g' while picker is open goes to picker, NOT buffer_vim's "g g" chord!
    buffer_log.borrow_mut().events.clear();
    host.dispatch_intent(EditIntent::KeyChord(chord_char('g')), 20)
        .unwrap_or_else(|e| panic!("type g in picker: {e}"));
    host.dispatch_intent(EditIntent::KeyChord(chord_char('g')), 30)
        .unwrap_or_else(|e| panic!("type g2 in picker: {e}"));
    assert_eq!(*captured_inputs.borrow(), vec!["g", "g"]);
    assert!(buffer_log.borrow().events.is_empty());

    // Pressing Esc closes overlay and restores BufferView focus.
    host.dispatch_intent(
        EditIntent::KeyChord(KeyChord {
            key: KeyCode::Escape,
            modifiers: KeyModifiers::default(),
        }),
        40,
    )
    .unwrap_or_else(|e| panic!("esc picker: {e}"));
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));

    // Now 'g g' reaches buffer_vim keymap!
    let gg_report = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('g')), 50)
        .unwrap_or_else(|e| panic!("g1: {e}"));
    assert_eq!(gg_report.dispatch, PluginDispatch::Pending);
    let gg_report_2 = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('g')), 60)
        .unwrap_or_else(|e| panic!("g2: {e}"));
    assert_eq!(
        gg_report_2.resolved_commands,
        vec!["plugin_default_action".to_owned()]
    );

    // CommandLine focus transition.
    host.dispatch_intent(EditIntent::KeyChord(chord_char(':')), 70)
        .unwrap_or_else(|e| panic!("open cmdline: {e}"));
    assert_eq!(host.focus_target(), &FocusTarget::CommandLine);
}

#[test]
fn theme_tokens_hex_parsing_capture_fallback_diagnostics_and_css_vars() {
    assert_eq!(
        RgbaColor::parse_hex("#abc").unwrap_or_else(|e| panic!("rgb: {e}")),
        RgbaColor::new(0xaa, 0xbb, 0xcc, 0xff)
    );
    assert_eq!(
        RgbaColor::parse_hex("#112233").unwrap_or_else(|e| panic!("rrggbb: {e}")),
        RgbaColor::new(0x11, 0x22, 0x33, 0xff)
    );
    assert_eq!(
        RgbaColor::parse_hex("#11223380").unwrap_or_else(|e| panic!("rrggbbaa: {e}")),
        RgbaColor::new(0x11, 0x22, 0x33, 0x80)
    );
    assert!(matches!(
        RgbaColor::parse_hex("112233"),
        Err(ThemeError::InvalidHexColor { .. })
    ));
    assert!(matches!(
        RgbaColor::parse_hex("#12345"),
        Err(ThemeError::InvalidHexColor { .. })
    ));
    assert!(matches!(
        RgbaColor::parse_hex("#zzzzzz"),
        Err(ThemeError::InvalidHexColor { .. })
    ));

    let mut syntax = BTreeMap::new();
    syntax.insert("keyword".to_owned(), "#ff79c6".to_owned());
    syntax.insert("keyword.control".to_owned(), "#bd93f9".to_owned());
    let mut diagnostics = BTreeMap::new();
    diagnostics.insert("error".to_owned(), "#ff5555".to_owned());
    diagnostics.insert("warning".to_owned(), "#f1fa8c".to_owned());
    diagnostics.insert("info".to_owned(), "#8be9fd".to_owned());
    diagnostics.insert("hint".to_owned(), "#50fa7b".to_owned());

    let tokens = ThemeTokens {
        name: "dracula-ish".to_owned(),
        appearance: ThemeAppearance::Dark,
        background: "#282a36".to_owned(),
        foreground: "#f8f8f2".to_owned(),
        selection: "#44475a".to_owned(),
        cursor: "#f8f8f2".to_owned(),
        gutter_fg: "#6272a4".to_owned(),
        gutter_bg: "#282a36".to_owned(),
        line_highlight: "#44475a".to_owned(),
        status_bg: "#21222c".to_owned(),
        status_fg: "#f8f8f2".to_owned(),
        syntax,
        diagnostics,
    };

    let resolved = ResolvedTheme::from_tokens(&tokens)
        .unwrap_or_else(|e| panic!("from_tokens: {e}"));
    assert_eq!(resolved.background.to_u8_array(), [0x28, 0x2a, 0x36, 0xff]);
    assert_eq!(
        resolved.syntax_color("keyword.control.rust"),
        RgbaColor::rgb(0xbd, 0x93, 0xf9)
    );
    assert_eq!(
        resolved.syntax_color("@keyword.operator"),
        RgbaColor::rgb(0xff, 0x79, 0xc6)
    );
    assert_eq!(resolved.syntax_color("unknown.capture"), resolved.foreground);

    assert_eq!(
        resolved.diagnostic_color("error"),
        RgbaColor::rgb(0xff, 0x55, 0x55)
    );
    assert_eq!(
        resolved.diagnostic_color("Warning"),
        RgbaColor::rgb(0xf1, 0xfa, 0x8c)
    );
    assert_eq!(
        resolved.diagnostic_color("info"),
        RgbaColor::rgb(0x8b, 0xe9, 0xfd)
    );
    assert_eq!(
        resolved.diagnostic_color("hint"),
        RgbaColor::rgb(0x50, 0xfa, 0x7b)
    );

    let css = resolved.to_css_vars();
    assert_eq!(css.get("--slimvim-appearance").map(String::as_str), Some("dark"));
    assert_eq!(css.get("--slimvim-bg").map(String::as_str), Some("#282a36"));
    assert_eq!(css.get("--slimvim-fg").map(String::as_str), Some("#f8f8f2"));
    assert_eq!(
        css.get("--slimvim-syntax-keyword-control").map(String::as_str),
        Some("#bd93f9")
    );
    assert_eq!(
        css.get("--slimvim-diagnostic-error").map(String::as_str),
        Some("#ff5555")
    );

    let f32s = RgbaColor::new(255, 0, 0, 255).to_f32_array();
    assert!((f32s[0] - 1.0).abs() < f32::EPSILON);
    assert!((f32s[3] - 1.0).abs() < f32::EPSILON);
}

#[test]
fn overlay_keymap_precedence_replay_and_disabling_overlay_owner_restores_focus() {
    let mut host = HostBootstrap::new(test_workspace());
    let log = Rc::new(RefCell::new(ProbeLog::default()));
    let captured_inputs = Rc::new(RefCell::new(Vec::new()));

    host.register_plugin(
        Box::new(RecordingPlugin::new("vim", true, Rc::clone(&log))),
        0,
    )
    .unwrap_or_else(|e| panic!("register vim: {e}"));
    host.register_plugin(
        Box::new(OverlayFirstPlugin {
            id: "picker",
            overlay_id: "files_picker",
            captured_inputs,
        }),
        0,
    )
    .unwrap_or_else(|e| panic!("register picker: {e}"));

    // User keymap binds 'x' in normal mode and '*' mode; overlay keymap overrides <CR> for picker.
    host.apply_config(
        ConfigFile {
            keymaps: vec![
                KeymapBinding {
                    mode: "*".to_owned(),
                    sequence: "<CR>".to_owned(),
                    command: "custom_user_action".to_owned(),
                    args: vec!["user".to_owned()],
                },
                KeymapBinding {
                    mode: "normal".to_owned(),
                    sequence: "g".to_owned(),
                    command: "custom_user_action".to_owned(),
                    args: vec!["g".to_owned()],
                },
                KeymapBinding {
                    mode: "normal".to_owned(),
                    sequence: "g g".to_owned(),
                    command: "plugin_default_action".to_owned(),
                    args: Vec::new(),
                },
            ],
            ..ConfigFile::default()
        },
        0,
    )
    .unwrap_or_else(|e| panic!("apply_config: {e}"));

    host.register_overlay_keymap(
        "files_picker",
        KeymapBinding {
            mode: "*".to_owned(),
            sequence: "<CR>".to_owned(),
            command: "overlay_action".to_owned(),
            args: vec!["confirm".to_owned()],
        },
    )
    .unwrap_or_else(|e| panic!("register_overlay_keymap: {e}"));

    // Outside overlay: <CR> resolves User keymap.
    let outside = host
        .dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Enter,
                modifiers: KeyModifiers::default(),
            }),
            10,
        )
        .unwrap_or_else(|e| panic!("enter outside: {e}"));
    assert_eq!(outside.resolved_commands, vec!["custom_user_action".to_owned()]);

    // Open overlay: <CR> resolves Overlay keymap (higher precedence than User '*').
    host.dispatch_command("open_picker", &[], 20)
        .unwrap_or_else(|e| panic!("open_picker: {e}"));
    let inside = host
        .dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Enter,
                modifiers: KeyModifiers::default(),
            }),
            30,
        )
        .unwrap_or_else(|e| panic!("enter inside: {e}"));
    assert_eq!(inside.resolved_commands, vec!["overlay_action".to_owned()]);

    // Disabling the overlay-owning plugin clears the overlay and restores BufferView focus!
    host.disable_plugin("picker", 40)
        .unwrap_or_else(|e| panic!("disable picker: {e}"));
    assert!(host.active_overlay().is_none());
    assert!(matches!(host.focus_target(), FocusTarget::BufferView(_)));

    // Broken ambiguous prefix 'g' + 'z' flushes 'g' fallback and replays 'z'.
    log.borrow_mut().events.clear();
    let p1 = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('g')), 50)
        .unwrap_or_else(|e| panic!("g: {e}"));
    assert_eq!(p1.dispatch, PluginDispatch::Pending);
    let p2 = host
        .dispatch_intent(EditIntent::KeyChord(chord_char('z')), 60)
        .unwrap_or_else(|e| panic!("z: {e}"));
    assert_eq!(p2.resolved_commands, vec!["custom_user_action".to_owned()]);
    assert!(log.borrow().events.iter().any(|e| e == "vim:intent_pass"));
}

#[test]
fn keymap_special_tokens_shifted_chars_and_config_unknown_keys() {
    let special = parse_key_sequence("<S-Tab> <A-x> <M-s> <F12> <C--> <lt>")
        .unwrap_or_else(|e| panic!("parse special: {e}"));
    assert_eq!(special.len(), 6);
    assert_eq!(
        special.first().map(|c| (&c.key, c.modifiers.shift)),
        Some((&KeyCode::Tab, true))
    );
    assert_eq!(
        special.get(1).map(|c| (&c.key, c.modifiers.alt)),
        Some((&KeyCode::Char('x'), true))
    );
    assert_eq!(
        special.get(2).map(|c| (&c.key, c.modifiers.meta)),
        Some((&KeyCode::Char('s'), true))
    );
    assert_eq!(special.get(3).map(|c| &c.key), Some(&KeyCode::F(12)));
    assert_eq!(
        special.get(4).map(|c| (&c.key, c.modifiers.ctrl)),
        Some((&KeyCode::Char('-'), true))
    );
    assert_eq!(special.get(5).map(|c| &c.key), Some(&KeyCode::Char('<')));

    // Shifted uppercase 'G' from browser event normalizes to match declarative "G".
    let mut resolver = KeymapResolver::default();
    resolver.set_entries(vec![KeymapEntry {
        source: KeymapSource::User,
        mode: "normal".to_owned(),
        sequence: parse_key_sequence("G").unwrap_or_else(|e| panic!("G: {e}")),
        command: "goto_eof".to_owned(),
        args: Vec::new(),
    }]);
    let outcome = resolver.resolve_key(
        "normal",
        &FocusTarget::None,
        KeyChord {
            key: KeyCode::Char('G'),
            modifiers: KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            },
        },
        10,
    );
    assert!(matches!(outcome, ChordOutcome::Matched(ref b) if b.command == "goto_eof"));

    // Empty TOML/JSON config resolves to defaults; unknown top-level field is rejected.
    assert_eq!(
        parse_config_toml("").unwrap_or_else(|e| panic!("empty toml: {e}")),
        ConfigFile::default()
    );
    assert_eq!(
        parse_config_json("{}").unwrap_or_else(|e| panic!("empty json: {e}")),
        ConfigFile::default()
    );
    assert!(matches!(
        parse_config_toml("unknown_typo_field = true"),
        Err(ConfigError::InvalidStructure(_))
    ));
}

struct ViewActionsPlugin;

impl Plugin for ViewActionsPlugin {
    fn id(&self) -> &'static str {
        "view_actions"
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "open_rust_doc" => {
                let Some(raw_uri) = args.first() else {
                    return PluginDispatch::Pass;
                };
                let uri = Uri::parse(raw_uri).unwrap_or_else(|e| panic!("uri: {e}"));
                let text = args.get(1).cloned().unwrap_or_default();
                ctx.queue_view_action(ViewAction::Open {
                    uri,
                    text,
                    base_revision: None,
                    language_id: Some("rust".to_owned()),
                });
                PluginDispatch::Handled
            }
            "split_for_open" => {
                ctx.queue_view_action(ViewAction::Split {
                    target_view: None,
                    direction: SplitDirection::Horizontal,
                    buffer_id: None,
                });
                PluginDispatch::Handled
            }
            "focus_view" => {
                let Some(raw_id) = args.first() else {
                    return PluginDispatch::Pass;
                };
                let Ok(num) = raw_id.parse::<u64>() else {
                    return PluginDispatch::Pass;
                };
                ctx.queue_view_action(ViewAction::Focus(ViewId(num)));
                PluginDispatch::Handled
            }
            "close_view" => {
                let Some(raw_id) = args.first() else {
                    return PluginDispatch::Pass;
                };
                let Ok(num) = raw_id.parse::<u64>() else {
                    return PluginDispatch::Pass;
                };
                ctx.queue_view_action(ViewAction::Close(ViewId(num)));
                PluginDispatch::Handled
            }
            "open_custom_cmdline" => {
                ctx.set_overlay(OverlaySpec {
                    id: "custom_prompt".to_owned(),
                    kind: OverlayKind::CommandLine,
                    title: "Prompt".to_owned(),
                    prompt: "cmd> ".to_owned(),
                    input: String::new(),
                    items: Vec::new(),
                    selected_index: 0,
                    captures_focus: true,
                });
                PluginDispatch::Handled
            }
            "timeout_append" => {
                if let Some(buf) = ctx.active_buffer() {
                    let tx = Transaction::builder(buf.id())
                        .origin(EditOrigin::Plugin(self.id().to_owned()))
                        .replace(buf.len_bytes(), buf.len_bytes(), "!")
                        .build();
                    ctx.queue_transaction(tx);
                }
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }
}

#[test]
fn view_actions_open_focus_and_close_work_end_to_end() {
    let mut host = HostBootstrap::new(test_workspace());
    host.register_plugin(Box::new(ViewActionsPlugin), 0)
        .unwrap_or_else(|e| panic!("register: {e}"));

    let initial_view = host
        .workspace()
        .active_view_id()
        .unwrap_or_else(|| panic!("expected initial view"));
    assert_eq!(host.focus_target(), &FocusTarget::BufferView(initial_view));

    // Split so we have two views, then open a new Rust buffer via ViewAction::Open in the new split.
    host.dispatch_command("split_for_open", &[], 10)
        .unwrap_or_else(|e| panic!("split: {e}"));
    let second_view = host
        .workspace()
        .active_view_id()
        .unwrap_or_else(|| panic!("expected second view"));
    assert_ne!(second_view, initial_view);
    assert_eq!(host.focus_target(), &FocusTarget::BufferView(second_view));

    let opened_uri = Uri::mem("doc/main.rs").unwrap_or_else(|e| panic!("uri: {e}"));
    host.dispatch_command(
        "open_rust_doc",
        &[opened_uri.as_str().to_owned(), "fn main() {}\n".to_owned()],
        20,
    )
    .unwrap_or_else(|e| panic!("open_rust_doc: {e}"));

    let opened_buf_id = host
        .workspace()
        .buffer_id_for_uri(&opened_uri)
        .unwrap_or_else(|| panic!("buffer_id_for_uri missing"));
    let opened_buf = host
        .workspace()
        .buffer(opened_buf_id)
        .unwrap_or_else(|| panic!("buffer missing"));
    assert_eq!(opened_buf.text(), "fn main() {}\n");
    assert!(opened_buf.syntax().is_some());
    assert_eq!(
        host.workspace().active_view().map(|v| v.buffer_id),
        Some(opened_buf_id)
    );

    // ViewAction::Focus switches back to initial_view and updates FocusTarget.
    host.dispatch_command("focus_view", &[initial_view.0.to_string()], 30)
        .unwrap_or_else(|e| panic!("focus_view: {e}"));
    assert_eq!(host.workspace().active_view_id(), Some(initial_view));
    assert_eq!(host.focus_target(), &FocusTarget::BufferView(initial_view));

    // ViewAction::Close removes second_view; closing the last remaining view fails cleanly.
    host.dispatch_command("close_view", &[second_view.0.to_string()], 40)
        .unwrap_or_else(|e| panic!("close second_view: {e}"));
    assert!(host.workspace().view(second_view).is_none());
    assert_eq!(host.workspace().active_view_id(), Some(initial_view));

    let close_last = host.dispatch_command("close_view", &[initial_view.0.to_string()], 50);
    assert_eq!(
        close_last.err(),
        Some(HostError::Core(CoreError::CannotCloseLastView))
    );
}

#[test]
fn commandline_custom_id_matches_overlay_keymap_and_timeout_reports_transactions() {
    let mut host = HostBootstrap::new(test_workspace());
    host.keymap_resolver_mut().set_timeout_ms(200);
    host.register_plugin(Box::new(ViewActionsPlugin), 0)
        .unwrap_or_else(|e| panic!("register: {e}"));

    host.apply_config(
        ConfigFile {
            keymaps: vec![
                KeymapBinding {
                    mode: "normal".to_owned(),
                    sequence: "t".to_owned(),
                    command: "timeout_append".to_owned(),
                    args: Vec::new(),
                },
                KeymapBinding {
                    mode: "normal".to_owned(),
                    sequence: "t t".to_owned(),
                    command: "noop".to_owned(),
                    args: Vec::new(),
                },
            ],
            ..ConfigFile::default()
        },
        0,
    )
    .unwrap_or_else(|e| panic!("apply_config: {e}"));

    host.register_overlay_keymap(
        "custom_prompt",
        KeymapBinding {
            mode: "*".to_owned(),
            sequence: "<CR>".to_owned(),
            command: "timeout_append".to_owned(),
            args: Vec::new(),
        },
    )
    .unwrap_or_else(|e| panic!("register_overlay_keymap: {e}"));

    // Open CommandLine overlay with arbitrary id "custom_prompt".
    host.dispatch_command("open_custom_cmdline", &[], 10)
        .unwrap_or_else(|e| panic!("open_custom_cmdline: {e}"));
    assert_eq!(host.focus_target(), &FocusTarget::CommandLine);

    let cmdline_enter = host
        .dispatch_intent(
            EditIntent::KeyChord(KeyChord {
                key: KeyCode::Enter,
                modifiers: KeyModifiers::default(),
            }),
            20,
        )
        .unwrap_or_else(|e| panic!("cmdline enter: {e}"));
    assert_eq!(
        cmdline_enter.resolved_commands,
        vec!["timeout_append".to_owned()]
    );
    assert_eq!(cmdline_enter.transactions.len(), 1);

    // Clear overlay by disabling/restoring or manual clear via overlay plugin; let's test timeout report directly.
    let mut host2 = HostBootstrap::new(test_workspace());
    host2.keymap_resolver_mut().set_timeout_ms(200);
    host2
        .register_plugin(Box::new(ViewActionsPlugin), 0)
        .unwrap_or_else(|e| panic!("register: {e}"));
    host2
        .apply_config(
            ConfigFile {
                keymaps: vec![
                    KeymapBinding {
                        mode: "normal".to_owned(),
                        sequence: "t".to_owned(),
                        command: "timeout_append".to_owned(),
                        args: Vec::new(),
                    },
                    KeymapBinding {
                        mode: "normal".to_owned(),
                        sequence: "t t".to_owned(),
                        command: "noop".to_owned(),
                        args: Vec::new(),
                    },
                ],
                ..ConfigFile::default()
            },
            0,
        )
        .unwrap_or_else(|e| panic!("apply_config: {e}"));

    let pending = host2
        .dispatch_intent(EditIntent::KeyChord(chord_char('t')), 100)
        .unwrap_or_else(|e| panic!("t: {e}"));
    assert_eq!(pending.dispatch, PluginDispatch::Pending);

    let timeout_report = host2
        .tick_timeouts_with_report(300)
        .unwrap_or_else(|e| panic!("tick_timeouts_with_report: {e}"));
    assert!(timeout_report.timed_out.is_some());
    assert_eq!(
        timeout_report.resolved_commands,
        vec!["timeout_append".to_owned()]
    );
    assert_eq!(timeout_report.transactions.len(), 1);
    assert_eq!(
        host2
            .workspace()
            .active_view()
            .and_then(|v| host2.workspace().buffer(v.buffer_id))
            .map(|b| b.text()),
        Some("hello!".to_owned())
    );
}

struct ThemeSwitcherPlugin;

impl Plugin for ThemeSwitcherPlugin {
    fn id(&self) -> &'static str {
        "theme_switcher"
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if name == "custom.apply_nord" {
            if let Some(tokens) = slimvim_protocol::builtin_colorscheme("nord") {
                ctx.set_theme(tokens);
                ctx.set_status_message(Some("switched to nord via plugin".to_owned()));
            }
            return PluginDispatch::Handled;
        }
        let _ = args;
        PluginDispatch::Pass
    }
}

#[test]
fn runtime_colorscheme_commands_and_plugin_set_theme_update_host_state() {
    let mut host = HostBootstrap::new(test_workspace());
    assert_eq!(host.theme().name, "slimvim-default");

    let list_report = host
        .dispatch_command("colorscheme.list", &[], 1)
        .unwrap_or_else(|e| panic!("colorscheme.list: {e}"));
    assert_eq!(list_report.dispatch, PluginDispatch::Handled);
    let list_status = host.status_message().unwrap_or("");
    assert!(list_status.contains("tokyonight-night"));
    assert!(list_status.contains("active: slimvim-default"));

    let set_report = host
        .dispatch_command(
            "colorscheme.set",
            &["catppuccin-latte".to_owned()],
            2,
        )
        .unwrap_or_else(|e| panic!("colorscheme.set: {e}"));
    assert_eq!(set_report.dispatch, PluginDispatch::Handled);
    assert_eq!(host.theme().name, "catppuccin-latte");
    assert_eq!(host.theme().appearance, ThemeAppearance::Light);
    assert_eq!(host.config().theme.name, "catppuccin-latte");
    assert_eq!(host.status_message(), Some("colorscheme: catppuccin-latte"));

    let unknown_report = host
        .dispatch_command("colorscheme.set", &["does-not-exist".to_owned()], 3)
        .unwrap_or_else(|e| panic!("unknown colorscheme: {e}"));
    assert_eq!(unknown_report.dispatch, PluginDispatch::Handled);
    assert_eq!(host.theme().name, "catppuccin-latte");
    assert!(
        host.status_message()
            .unwrap_or("")
            .contains("unknown colorscheme 'does-not-exist'")
    );

    host.register_plugin(Box::new(ThemeSwitcherPlugin), 4)
        .unwrap_or_else(|e| panic!("register ThemeSwitcherPlugin: {e}"));
    let plugin_report = host
        .dispatch_command("custom.apply_nord", &[], 5)
        .unwrap_or_else(|e| panic!("custom.apply_nord: {e}"));
    assert_eq!(plugin_report.dispatch, PluginDispatch::Handled);
    assert_eq!(host.theme().name, "nord");
    assert_eq!(host.config().theme.name, "nord");
    assert_eq!(host.status_message(), Some("switched to nord via plugin"));
}
