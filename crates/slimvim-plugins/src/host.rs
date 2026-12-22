use crate::command_palette::{WHICH_KEY_OVERLAY_ID, resolve_leader_chords_from_settings};
use crate::config::ConfigError;
use crate::context::{OverlayKind, OverlaySpec, OverlayUpdate, PluginContext, PluginEffects, ViewAction};
use crate::keymap::{
    ChordOutcome, KeymapEntry, KeymapError, KeymapResolver, KeymapSource, PendingOperator,
    parse_key_sequence, parse_key_sequence_with_leaders,
};
use crate::plugin::{
    CommandDescriptor, DisplayOptions, Plugin, PluginDispatch, PluginState, TimeoutEvent,
};
use crate::settings::UiSettings;
use crate::theme::{ResolvedTheme, ThemeError};
use slimvim_core::wal::WalTxKind;
use slimvim_core::{
    BufferId, BufferRevision, CoreError, EditIntent, EditOrigin, Selection, SelectionSet,
    Transaction, TransactionReceipt, ViewId, ViewState, Workspace,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, KeymapBinding, SystemRequestEnvelope, SystemResponse,
    SystemResponseEnvelope, Uri,
};
use thiserror::Error;

const MAX_EFFECT_DEPTH: usize = 16;

/// Active input focus target ordered by priority.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FocusTarget {
    BufferView(ViewId),
    Overlay(String),
    CommandLine,
    None,
}

/// Stack-based focus router ensuring overlays and command lines receive input before buffer views.
#[derive(Debug, Clone, Default)]
pub struct FocusRouter {
    stack: Vec<FocusTarget>,
}

impl FocusRouter {
    #[must_use]
    pub const fn new() -> Self {
        Self { stack: Vec::new() }
    }

    #[must_use]
    pub fn current(&self) -> &FocusTarget {
        self.stack.last().unwrap_or(&FocusTarget::None)
    }

    #[must_use]
    pub fn stack(&self) -> &[FocusTarget] {
        &self.stack
    }

    pub fn sync_active_view(&mut self, view_id: Option<ViewId>) {
        let base = view_id.map_or(FocusTarget::None, FocusTarget::BufferView);
        match self.stack.first_mut() {
            Some(first @ (FocusTarget::BufferView(_) | FocusTarget::None)) => {
                *first = base;
            }
            Some(_) => {
                if !matches!(base, FocusTarget::None) {
                    self.stack.insert(0, base);
                }
            }
            None => {
                if !matches!(base, FocusTarget::None) {
                    self.stack.push(base);
                }
            }
        }
    }

    pub fn push_overlay(&mut self, target: FocusTarget) {
        if !matches!(target, FocusTarget::Overlay(_) | FocusTarget::CommandLine) {
            return;
        }
        if self.stack.last() != Some(&target) {
            self.stack.push(target);
        }
    }

    pub fn replace_or_push_overlay(&mut self, target: FocusTarget) {
        if !matches!(target, FocusTarget::Overlay(_) | FocusTarget::CommandLine) {
            return;
        }
        if matches!(
            self.stack.last(),
            Some(FocusTarget::Overlay(_) | FocusTarget::CommandLine)
        ) {
            self.stack.pop();
        }
        self.stack.push(target);
    }

    pub fn pop_overlay(&mut self) -> Option<FocusTarget> {
        if matches!(
            self.stack.last(),
            Some(FocusTarget::Overlay(_) | FocusTarget::CommandLine)
        ) {
            self.stack.pop()
        } else {
            None
        }
    }

    pub fn clear_overlays(&mut self) {
        self.stack
            .retain(|t| !matches!(t, FocusTarget::Overlay(_) | FocusTarget::CommandLine));
    }
}

/// Errors returned by `HostBootstrap` operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HostError {
    #[error("plugin '{0}' is already registered")]
    DuplicatePlugin(String),
    #[error("plugin '{0}' is not registered")]
    UnknownPlugin(String),
    #[error("no active view available for view action")]
    NoActiveView,
    #[error("effect recursion depth exceeded")]
    EffectRecursionLimit,
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Theme(#[from] ThemeError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Keymap(#[from] KeymapError),
}

/// WAL-compatible transaction record produced during a `HostBootstrap` dispatch.
#[derive(Debug, Clone)]
pub struct CommittedWalTx {
    pub buffer_id: BufferId,
    pub from_rev: BufferRevision,
    pub to_rev: BufferRevision,
    pub kind: WalTxKind,
}

/// Summary of a single `HostBootstrap` dispatch or lifecycle invocation.
#[derive(Debug, Clone)]
pub struct DispatchReport {
    pub dispatch: PluginDispatch,
    pub transactions: Vec<TransactionReceipt>,
    pub wal_txs: Vec<CommittedWalTx>,
    pub timed_out: Option<TimeoutEvent>,
    pub resolved_commands: Vec<String>,
}

impl Default for DispatchReport {
    fn default() -> Self {
        Self {
            dispatch: PluginDispatch::Pass,
            transactions: Vec::new(),
            wal_txs: Vec::new(),
            timed_out: None,
            resolved_commands: Vec::new(),
        }
    }
}

struct PluginSlot {
    plugin: Box<dyn Plugin>,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct OverlayKeymapRecord {
    overlay_id: String,
    binding: KeymapBinding,
}

struct HostState {
    workspace: Workspace,
    active_mode: String,
    theme: ResolvedTheme,
    config: ConfigFile,
    plugin_states: Vec<(String, bool)>,
    focus_router: FocusRouter,
    keymap_resolver: KeymapResolver,
    active_overlay: Option<OverlaySpec>,
    overlay_owner: Option<String>,
    overlay_keymaps: Vec<OverlayKeymapRecord>,
    status_message: Option<String>,
    clipboard_text: String,
    clipboard_outbox: Vec<String>,
    extra_commands: Vec<CommandDescriptor>,
    registered_commands_cache: Vec<CommandDescriptor>,
    active_keymaps_cache: Vec<KeymapEntry>,
    host_command_outbox: Vec<(String, Vec<String>)>,
    next_request_id: u64,
    outbound_requests: Vec<SystemRequestEnvelope>,
}

/// Owns the plugin registry, configuration, keymap resolver, focus router, and `Workspace` commit boundary.
pub struct HostBootstrap {
    state: HostState,
    plugins: Vec<PluginSlot>,
}

impl HostBootstrap {
    #[must_use]
    pub fn new(workspace: Workspace) -> Self {
        let mut focus_router = FocusRouter::new();
        focus_router.sync_active_view(workspace.active_view_id());

        let mut host = Self {
            state: HostState {
                workspace,
                active_mode: "normal".to_owned(),
                theme: ResolvedTheme::default(),
                config: ConfigFile::default(),
                plugin_states: Vec::new(),
                focus_router,
                keymap_resolver: KeymapResolver::default(),
                active_overlay: None,
                overlay_owner: None,
                overlay_keymaps: Vec::new(),
                status_message: None,
                clipboard_text: String::new(),
                clipboard_outbox: Vec::new(),
                extra_commands: Vec::new(),
                registered_commands_cache: Vec::new(),
                active_keymaps_cache: Vec::new(),
                host_command_outbox: Vec::new(),
                next_request_id: 1,
                outbound_requests: Vec::new(),
            },
            plugins: Vec::new(),
        };
        host.rebuild_command_catalog();
        host
    }

    #[must_use]
    pub const fn workspace(&self) -> &Workspace {
        &self.state.workspace
    }

    #[must_use]
    pub const fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.state.workspace
    }

    pub fn open_buffer(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
        now_ms: u64,
    ) -> Result<(BufferId, ViewId), HostError> {
        let had_view = !self.state.workspace.view_ids().is_empty();
        let (buffer_id, view_id) = self.state.workspace.open_buffer_with_language_id(
            uri,
            text,
            base_revision,
            language_id,
        )?;
        if !had_view {
            self.apply_config_viewport_options_to_view(view_id);
        }
        self.state
            .focus_router
            .sync_active_view(self.state.workspace.active_view_id());
        let mut report = DispatchReport::default();
        self.notify_buffer_open(buffer_id, now_ms, &mut report, 0)?;
        Ok((buffer_id, view_id))
    }

    pub fn replace_or_open_buffer(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        buffer_revision: BufferRevision,
        language_id: Option<&str>,
        now_ms: u64,
    ) -> Result<(BufferId, ViewId), HostError> {
        let existing = self.state.workspace.buffer_id_for_uri(&uri);
        let had_view = !self.state.workspace.view_ids().is_empty();
        let (buffer_id, view_id) = self.state.workspace.replace_or_open_buffer(
            uri.clone(),
            text,
            base_revision,
            buffer_revision,
            language_id,
        )?;
        if !had_view {
            self.apply_config_viewport_options_to_view(view_id);
        }
        self.state
            .focus_router
            .sync_active_view(self.state.workspace.active_view_id());
        let mut report = DispatchReport::default();
        if let Some(old_id) = existing {
            self.notify_buffer_close(old_id, &uri, now_ms, &mut report, 0)?;
        }
        self.notify_buffer_open(buffer_id, now_ms, &mut report, 0)?;
        Ok((buffer_id, view_id))
    }

    pub fn apply_transaction(
        &mut self,
        tx: Transaction,
        now_ms: u64,
    ) -> Result<TransactionReceipt, HostError> {
        let receipt = self.state.workspace.apply_transaction(tx)?;
        let mut report = DispatchReport::default();
        self.notify_transaction(&receipt, now_ms, &mut report, 0)?;
        Ok(receipt)
    }

    pub fn undo(
        &mut self,
        view_id: ViewId,
        now_ms: u64,
    ) -> Result<Option<TransactionReceipt>, HostError> {
        let Some(receipt) = self.state.workspace.undo(view_id)? else {
            return Ok(None);
        };
        let mut report = DispatchReport::default();
        self.notify_transaction(&receipt, now_ms, &mut report, 0)?;
        Ok(Some(receipt))
    }

    pub fn redo(
        &mut self,
        view_id: ViewId,
        now_ms: u64,
    ) -> Result<Option<TransactionReceipt>, HostError> {
        let Some(receipt) = self.state.workspace.redo(view_id)? else {
            return Ok(None);
        };
        let mut report = DispatchReport::default();
        self.notify_transaction(&receipt, now_ms, &mut report, 0)?;
        Ok(Some(receipt))
    }

    pub fn notify_buffer_saved(
        &mut self,
        buffer_id: BufferId,
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        self.notify_buffer_save(buffer_id, now_ms, &mut report, 0)?;
        Ok(report)
    }

    pub fn notify_buffer_closed(
        &mut self,
        buffer_id: BufferId,
        uri: &Uri,
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        self.notify_buffer_close(buffer_id, uri, now_ms, &mut report, 0)?;
        Ok(report)
    }

    #[must_use]
    pub fn active_mode(&self) -> &str {
        &self.state.active_mode
    }

    pub fn set_mode(&mut self, mode: impl Into<String>) {
        let next = mode.into();
        if self.state.active_mode != next {
            self.state.active_mode = next;
            self.state.keymap_resolver.clear_pending();
        }
    }

    #[must_use]
    pub const fn theme(&self) -> &ResolvedTheme {
        &self.state.theme
    }

    #[must_use]
    pub const fn config(&self) -> &ConfigFile {
        &self.state.config
    }

    #[must_use]
    pub fn focus_target(&self) -> &FocusTarget {
        self.state.focus_router.current()
    }

    #[must_use]
    pub const fn focus_router(&self) -> &FocusRouter {
        &self.state.focus_router
    }

    /// Synchronize `FocusRouter` with `workspace.active_view_id()` after external workspace mutations.
    pub fn sync_focus_to_active_view(&mut self) {
        self.state
            .focus_router
            .sync_active_view(self.state.workspace.active_view_id());
    }

    #[must_use]
    pub const fn active_overlay(&self) -> Option<&OverlaySpec> {
        self.state.active_overlay.as_ref()
    }

    #[must_use]
    pub fn status_message(&self) -> Option<&str> {
        self.state.status_message.as_deref()
    }

    #[must_use]
    pub fn display_options(&self) -> DisplayOptions {
        self.plugins
            .iter()
            .rev()
            .filter(|slot| slot.enabled)
            .find_map(|slot| slot.plugin.display_options())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn clipboard_text(&self) -> &str {
        &self.state.clipboard_text
    }

    pub fn take_clipboard_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.state.clipboard_outbox)
    }

    pub fn register_host_command(&mut self, desc: CommandDescriptor) {
        if let Some(existing) = self
            .state
            .extra_commands
            .iter_mut()
            .find(|c| c.id == desc.id)
        {
            *existing = desc;
        } else {
            self.state.extra_commands.push(desc);
        }
        self.rebuild_command_catalog();
    }

    pub fn take_host_command_outbox(&mut self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut self.state.host_command_outbox)
    }

    #[must_use]
    pub fn registered_commands(&self) -> &[CommandDescriptor] {
        &self.state.registered_commands_cache
    }

    pub fn set_clipboard_text(&mut self, text: impl Into<String>) {
        let next = text.into();
        self.state.clipboard_text = next.clone();
        self.sync_clipboard_plugin_silent(&next);
    }

    fn sync_clipboard_plugin_silent(&mut self, text: &str) {
        let Some(idx) = self
            .plugins
            .iter()
            .position(|slot| slot.enabled && slot.plugin.id() == "clipboard")
        else {
            return;
        };
        let Some(slot) = self.plugins.get_mut(idx) else {
            return;
        };
        let plugin_id = slot.plugin.id();
        let settings = self.state.config.plugin_settings.get(plugin_id);
        let mut ctx = PluginContext::new(
            plugin_id,
            &self.state.workspace,
            &self.state.active_mode,
            &self.state.clipboard_text,
            &self.state.theme,
            &self.state.config,
            &self.state.plugin_states,
            &self.state.registered_commands_cache,
            &self.state.active_keymaps_cache,
            self.state.focus_router.current(),
            self.state.keymap_resolver.pending_operator(),
            self.state.active_overlay.as_ref(),
            settings,
            &mut self.state.next_request_id,
        );
        let _ = slot
            .plugin
            .handle_command("clipboard.set", &[text.to_owned()], &mut ctx);
    }

    #[must_use]
    pub const fn keymap_resolver(&self) -> &KeymapResolver {
        &self.state.keymap_resolver
    }

    #[must_use]
    pub const fn keymap_resolver_mut(&mut self) -> &mut KeymapResolver {
        &mut self.state.keymap_resolver
    }

    pub fn register_plugin(
        &mut self,
        plugin: Box<dyn Plugin>,
        now_ms: u64,
    ) -> Result<(), HostError> {
        let id = plugin.id().to_owned();
        if self.plugins.iter().any(|slot| slot.plugin.id() == id) {
            return Err(HostError::DuplicatePlugin(id));
        }
        let enabled = self.resolve_enabled_for(&id, plugin.default_enabled());
        self.plugins.push(PluginSlot { plugin, enabled });
        self.sync_plugin_states();
        let idx = self.plugins.len().saturating_sub(1);

        let mut report = DispatchReport::default();
        self.invoke_slot(idx, |p, ctx| p.on_register(ctx), now_ms, &mut report, 0)?;

        if enabled {
            self.invoke_slot(idx, |p, ctx| p.on_enable(ctx), now_ms, &mut report, 0)?;
            self.invoke_slot_with_settings(
                idx,
                |p, settings, ctx| p.on_config_change(settings, ctx),
                now_ms,
                &mut report,
                0,
            )?;
        }

        self.rebuild_keymaps()?;
        Ok(())
    }

    pub fn register_overlay_keymap(
        &mut self,
        overlay_id: &str,
        binding: KeymapBinding,
    ) -> Result<(), HostError> {
        parse_key_sequence(&binding.sequence)?;
        self.state.overlay_keymaps.push(OverlayKeymapRecord {
            overlay_id: overlay_id.to_owned(),
            binding,
        });
        self.rebuild_keymaps()
    }

    pub fn enable_plugin(&mut self, id: &str, now_ms: u64) -> Result<(), HostError> {
        self.set_plugin_enabled(id, true, now_ms)
    }

    pub fn disable_plugin(&mut self, id: &str, now_ms: u64) -> Result<(), HostError> {
        self.set_plugin_enabled(id, false, now_ms)
    }

    pub fn set_plugin_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        now_ms: u64,
    ) -> Result<(), HostError> {
        let idx = self
            .plugins
            .iter()
            .position(|slot| slot.plugin.id() == id)
            .ok_or_else(|| HostError::UnknownPlugin(id.to_owned()))?;

        let was_enabled = self
            .plugins
            .get(idx)
            .map(|slot| slot.enabled)
            .unwrap_or(false);
        if was_enabled == enabled {
            return Ok(());
        }

        if let Some(slot) = self.plugins.get_mut(idx) {
            slot.enabled = enabled;
        }
        self.sync_plugin_states();

        let mut report = DispatchReport::default();
        if enabled {
            self.invoke_slot(idx, |p, ctx| p.on_enable(ctx), now_ms, &mut report, 0)?;
            self.invoke_slot_with_settings(
                idx,
                |p, settings, ctx| p.on_config_change(settings, ctx),
                now_ms,
                &mut report,
                0,
            )?;
        } else {
            self.invoke_slot(idx, |p, ctx| p.on_disable(ctx), now_ms, &mut report, 0)?;
            self.clear_overlay_if_owned_by(id, now_ms, &mut report, 0)?;
        }

        self.rebuild_keymaps()?;
        Ok(())
    }

    #[must_use]
    pub fn is_plugin_enabled(&self, id: &str) -> Option<bool> {
        self.plugins
            .iter()
            .find(|slot| slot.plugin.id() == id)
            .map(|slot| slot.enabled)
    }

    #[must_use]
    pub fn plugins(&self) -> Vec<PluginState> {
        self.plugins
            .iter()
            .map(|slot| PluginState {
                descriptor: slot.plugin.descriptor(),
                enabled: slot.enabled,
            })
            .collect()
    }

    pub fn apply_config(
        &mut self,
        config: ConfigFile,
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        self.apply_config_internal(config, None, true, now_ms, &mut report, 0)?;
        Ok(report)
    }

    fn apply_config_internal(
        &mut self,
        config: ConfigFile,
        skip_on_config_plugin_id: Option<&str>,
        sync_viewports_from_ui: bool,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        let resolved_theme = ResolvedTheme::from_tokens(&config.theme)?;
        // Validate config keymaps before mutating host state.
        for kb in &config.keymaps {
            parse_key_sequence(&kb.sequence)?;
        }

        let prev_config = std::mem::replace(&mut self.state.config, config);
        self.state.theme = resolved_theme;

        if sync_viewports_from_ui
            || prev_config.plugin_settings.get("ui") != self.state.config.plugin_settings.get("ui")
        {
            for view_id in self.state.workspace.view_ids() {
                self.apply_config_viewport_options_to_view(view_id);
            }
        }

        let count = self.plugins.len();
        for idx in 0..count {
            let (id, default_enabled, was_enabled) = match self.plugins.get(idx) {
                Some(slot) => (
                    slot.plugin.id().to_owned(),
                    slot.plugin.default_enabled(),
                    slot.enabled,
                ),
                None => continue,
            };
            let should_enable = Self::resolve_enabled_for_transition(
                &id,
                &prev_config,
                &self.state.config,
                was_enabled,
                default_enabled,
            );
            if let Some(slot) = self.plugins.get_mut(idx) {
                slot.enabled = should_enable;
            }
            self.sync_plugin_states();
            if !was_enabled && should_enable {
                self.invoke_slot(idx, |p, ctx| p.on_enable(ctx), now_ms, report, depth)?;
            } else if was_enabled && !should_enable {
                self.invoke_slot(idx, |p, ctx| p.on_disable(ctx), now_ms, report, depth)?;
                self.clear_overlay_if_owned_by(&id, now_ms, report, depth)?;
            }
            if should_enable && skip_on_config_plugin_id != Some(id.as_str()) {
                self.invoke_slot_with_settings(
                    idx,
                    |p, settings, ctx| p.on_config_change(settings, ctx),
                    now_ms,
                    report,
                    depth,
                )?;
            }
        }

        self.rebuild_keymaps()?;
        Ok(())
    }

    pub fn dispatch_intent(
        &mut self,
        intent: EditIntent,
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        self.dispatch_intent_into(intent, now_ms, &mut report, 0)?;
        Ok(report)
    }

    pub fn dispatch_command(
        &mut self,
        name: &str,
        args: &[String],
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        report.dispatch = self.dispatch_command_into(name, args, now_ms, &mut report, 0)?;
        Ok(report)
    }

    pub fn tick_timeouts(&mut self, now_ms: u64) -> Result<Option<TimeoutEvent>, HostError> {
        let mut report = DispatchReport::default();
        self.tick_timeouts_into(now_ms, &mut report)
    }

    pub fn tick_timeouts_with_report(&mut self, now_ms: u64) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        let event = self.tick_timeouts_into(now_ms, &mut report)?;
        report.timed_out = event;
        Ok(report)
    }

    fn tick_timeouts_into(
        &mut self,
        now_ms: u64,
        report: &mut DispatchReport,
    ) -> Result<Option<TimeoutEvent>, HostError> {
        let prev_pending = self.state.keymap_resolver.pending_sequence().to_vec();
        let outcome = self.state.keymap_resolver.tick(
            &self.state.active_mode,
            self.state.focus_router.current(),
            now_ms,
        );
        let Some(ChordOutcome::TimedOut {
            expired_sequence,
            fallback,
            expired_operator,
        }) = outcome
        else {
            return Ok(None);
        };

        if self.state.keymap_resolver.pending_sequence() != prev_pending.as_slice() {
            self.notify_pending_keys(now_ms, report, 0)?;
        }

        let event = TimeoutEvent {
            expired_sequence,
            expired_operator,
        };
        self.notify_timeout(&event, now_ms, report, 0)?;

        if let Some(binding) = fallback {
            report.resolved_commands.push(binding.command.clone());
            report.dispatch = self.dispatch_command_into(
                &binding.command,
                &binding.args,
                now_ms,
                report,
                0,
            )?;
        }

        Ok(Some(event))
    }

    pub fn handle_system_response(
        &mut self,
        envelope: SystemResponseEnvelope,
        now_ms: u64,
    ) -> Result<DispatchReport, HostError> {
        let mut report = DispatchReport::default();
        if let SystemResponse::Config(ref cfg) = envelope.response {
            let cfg_report = self.apply_config((**cfg).clone(), now_ms)?;
            report.transactions.extend(cfg_report.transactions);
        }

        let count = self.plugins.len();
        for idx in 0..count {
            let is_enabled = self.plugins.get(idx).is_some_and(|s| s.enabled);
            if !is_enabled {
                continue;
            }
            self.invoke_slot(
                idx,
                |p, ctx| p.on_system_response(envelope.id.as_ref(), &envelope.response, ctx),
                now_ms,
                &mut report,
                0,
            )?;
        }
        Ok(report)
    }

    pub fn drain_system_requests(&mut self) -> Vec<SystemRequestEnvelope> {
        std::mem::take(&mut self.state.outbound_requests)
    }

    fn dispatch_intent_into(
        &mut self,
        intent: EditIntent,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        if depth > MAX_EFFECT_DEPTH {
            return Err(HostError::EffectRecursionLimit);
        }

        if depth == 0
            && match &intent {
                EditIntent::KeyChord(_) => true,
                EditIntent::Text(t) => !matches!(t, slimvim_core::TextIntent::SetSelections { .. }),
                EditIntent::Command { .. } => false,
            }
            && self
                .state
                .status_message
                .as_deref()
                .is_some_and(|msg| !msg.starts_with("recording @"))
        {
            self.state.status_message = None;
        }

        match intent {
            EditIntent::Command { name, args } => {
                report.dispatch =
                    self.dispatch_command_into(&name, &args, now_ms, report, depth)?;
            }
            EditIntent::KeyChord(chord) => {
                // If only a pending operator expired before this chord, fire timeout first.
                if self.state.keymap_resolver.pending_sequence().is_empty()
                    && let Some(timeout) = self.tick_timeouts_into(now_ms, report)?
                {
                    report.timed_out = Some(timeout);
                }

                let prev_pending = self.state.keymap_resolver.pending_sequence().to_vec();
                let outcome = self.state.keymap_resolver.resolve_key(
                    &self.state.active_mode,
                    self.state.focus_router.current(),
                    chord,
                    now_ms,
                );
                let replay = self.state.keymap_resolver.take_replay();
                if self.state.keymap_resolver.pending_sequence() != prev_pending.as_slice() {
                    self.notify_pending_keys(now_ms, report, depth)?;
                }

                match outcome {
                    ChordOutcome::Matched(binding) => {
                        report.resolved_commands.push(binding.command.clone());
                        report.dispatch = self.dispatch_command_into(
                            &binding.command,
                            &binding.args,
                            now_ms,
                            report,
                            depth,
                        )?;
                        if report.dispatch == PluginDispatch::Pass {
                            report.dispatch = PluginDispatch::Handled;
                        }
                    }
                    ChordOutcome::Pending { .. } => {
                        report.dispatch = PluginDispatch::Pending;
                    }
                    ChordOutcome::Pass { chords } => {
                        if chords.is_empty() {
                            report.dispatch = PluginDispatch::Handled;
                        } else {
                            for c in chords {
                                let d = self.dispatch_intent_to_plugins(
                                    &EditIntent::KeyChord(c),
                                    now_ms,
                                    report,
                                    depth,
                                )?;
                                report.dispatch = d;
                            }
                        }
                    }
                    ChordOutcome::TimedOut {
                        expired_sequence,
                        fallback,
                        expired_operator,
                    } => {
                        let event = TimeoutEvent {
                            expired_sequence,
                            expired_operator,
                        };
                        self.notify_timeout(&event, now_ms, report, depth)?;
                        report.timed_out = Some(event);
                        if let Some(binding) = fallback {
                            report.resolved_commands.push(binding.command.clone());
                            report.dispatch = self.dispatch_command_into(
                                &binding.command,
                                &binding.args,
                                now_ms,
                                report,
                                depth,
                            )?;
                        }
                    }
                }

                for replayed in replay {
                    self.dispatch_intent_into(
                        EditIntent::KeyChord(replayed),
                        now_ms,
                        report,
                        depth.saturating_add(1),
                    )?;
                }
            }
            text_intent @ EditIntent::Text(_) => {
                report.dispatch =
                    self.dispatch_intent_to_plugins(&text_intent, now_ms, report, depth)?;
            }
        }
        Ok(())
    }

    fn dispatch_intent_to_plugins(
        &mut self,
        intent: &EditIntent,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<PluginDispatch, HostError> {
        let order = self.focused_plugin_order();
        for idx in order {
            let mut result = PluginDispatch::Pass;
            self.invoke_slot(
                idx,
                |p, ctx| {
                    result = p.handle_intent(intent, ctx);
                },
                now_ms,
                report,
                depth,
            )?;
            if result != PluginDispatch::Pass {
                return Ok(result);
            }
        }
        Ok(PluginDispatch::Pass)
    }

    fn dispatch_command_into(
        &mut self,
        name: &str,
        args: &[String],
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<PluginDispatch, HostError> {
        if depth > MAX_EFFECT_DEPTH {
            return Err(HostError::EffectRecursionLimit);
        }
        let order = self.focused_plugin_order();
        for idx in order {
            let mut result = PluginDispatch::Pass;
            self.invoke_slot(
                idx,
                |p, ctx| {
                    result = p.handle_command(name, args, ctx);
                },
                now_ms,
                report,
                depth,
            )?;
            if result != PluginDispatch::Pass {
                if name == "clipboard.set" {
                    self.state.clipboard_text = args.first().cloned().unwrap_or_default();
                }
                return Ok(result);
            }
        }
        if let Some(outcome) =
            crate::theme::handle_builtin_theme_command(name, args, &self.state.theme.name)
        {
            match outcome {
                crate::theme::BuiltinThemeCommandOutcome::SetTheme { tokens, status } => {
                    let resolved = ResolvedTheme::from_tokens(&tokens)?;
                    self.state.theme = resolved;
                    self.state.config.theme = *tokens;
                    self.state.status_message = Some(status);
                }
                crate::theme::BuiltinThemeCommandOutcome::StatusOnly(status) => {
                    self.state.status_message = Some(status);
                }
            }
            return Ok(PluginDispatch::Handled);
        }
        if self.state.extra_commands.iter().any(|cmd| cmd.id == name) {
            self.state
                .host_command_outbox
                .push((name.to_owned(), args.to_vec()));
            return Ok(PluginDispatch::Handled);
        }
        Ok(PluginDispatch::Pass)
    }

    fn focused_plugin_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.plugins.len());
        let overlay_owner_idx = if matches!(
            self.state.focus_router.current(),
            FocusTarget::Overlay(_) | FocusTarget::CommandLine
        ) {
            self.state.overlay_owner.as_deref().and_then(|owner_id| {
                self.plugins
                    .iter()
                    .position(|s| s.enabled && s.plugin.id() == owner_id)
            })
        } else {
            None
        };

        if let Some(owner) = overlay_owner_idx {
            order.push(owner);
        }
        for (idx, slot) in self.plugins.iter().enumerate() {
            if slot.enabled && Some(idx) != overlay_owner_idx {
                order.push(idx);
            }
        }
        order
    }

    fn invoke_slot<F>(
        &mut self,
        idx: usize,
        f: F,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError>
    where
        F: FnOnce(&mut dyn Plugin, &mut PluginContext<'_>),
    {
        self.invoke_slot_with_settings(idx, |plugin, _settings, ctx| f(plugin, ctx), now_ms, report, depth)
    }

    fn invoke_slot_with_settings<F>(
        &mut self,
        idx: usize,
        f: F,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError>
    where
        F: FnOnce(&mut dyn Plugin, Option<&serde_json::Value>, &mut PluginContext<'_>),
    {
        let (source_id, effects) = {
            let Some(slot) = self.plugins.get_mut(idx) else {
                return Ok(());
            };
            let plugin_id = slot.plugin.id();
            let settings = self.state.config.plugin_settings.get(plugin_id);
            let mut ctx = PluginContext::new(
                plugin_id,
                &self.state.workspace,
                &self.state.active_mode,
                &self.state.clipboard_text,
                &self.state.theme,
                &self.state.config,
                &self.state.plugin_states,
                &self.state.registered_commands_cache,
                &self.state.active_keymaps_cache,
                self.state.focus_router.current(),
                self.state.keymap_resolver.pending_operator(),
                self.state.active_overlay.as_ref(),
                settings,
                &mut self.state.next_request_id,
            );
            f(&mut *slot.plugin, settings, &mut ctx);
            (plugin_id.to_owned(), ctx.into_effects())
        };
        self.commit_effects(&source_id, effects, now_ms, report, depth)
    }

    fn commit_effects(
        &mut self,
        source_plugin_id: &str,
        effects: PluginEffects,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        if depth > MAX_EFFECT_DEPTH {
            return Err(HostError::EffectRecursionLimit);
        }
        let next_theme = effects
            .theme_update
            .map(|tokens| ResolvedTheme::from_tokens(&tokens).map(|resolved| (resolved, tokens)))
            .transpose()?;
        let next_depth = depth.saturating_add(1);
        let prev_focus = self.state.focus_router.current().clone();

        for tx in effects.transactions {
            let wal_kind = wal_kind_for_tx(&tx);
            let target_buffer = tx.target_buffer;
            let receipt = self.state.workspace.apply_transaction(tx)?;
            report.wal_txs.push(CommittedWalTx {
                buffer_id: target_buffer,
                from_rev: receipt.from_rev,
                to_rev: receipt.to_rev,
                kind: wal_kind,
            });
            report.transactions.push(receipt.clone());
            self.notify_transaction(&receipt, now_ms, report, next_depth)?;
        }

        let had_view_actions = !effects.view_actions.is_empty();
        let mut opened_buffers: Vec<BufferId> = Vec::new();
        for action in effects.view_actions {
            match action {
                ViewAction::Focus(view_id) => {
                    self.state.workspace.focus_view(view_id)?;
                }
                ViewAction::Split {
                    target_view,
                    direction,
                    buffer_id,
                } => {
                    let target = target_view
                        .or_else(|| self.state.workspace.active_view_id())
                        .ok_or(HostError::NoActiveView)?;
                    let new_view_id =
                        self.state
                            .workspace
                            .split_view(target, direction, buffer_id)?;
                    self.apply_config_viewport_options_to_view(new_view_id);
                }
                ViewAction::Close(view_id) => {
                    self.state.workspace.close_view(view_id)?;
                }
                ViewAction::Open {
                    uri,
                    text,
                    base_revision,
                    language_id,
                } => {
                    let had_view = !self.state.workspace.view_ids().is_empty();
                    let (buffer_id, view_id) = self.state.workspace.open_buffer_with_language_id(
                        uri,
                        &text,
                        base_revision,
                        language_id.as_deref(),
                    )?;
                    if !had_view {
                        self.apply_config_viewport_options_to_view(view_id);
                    }
                    opened_buffers.push(buffer_id);
                }
                ViewAction::OpenInSplit {
                    direction,
                    uri,
                    text,
                    base_revision,
                    language_id,
                } => {
                    let buffer_id = self.state.workspace.ensure_buffer_with_language_id(
                        uri.clone(),
                        &text,
                        base_revision.clone(),
                        language_id.as_deref(),
                    )?;
                    if let Some(target) = self.state.workspace.active_view_id() {
                        let new_view_id = self.state.workspace.split_view(
                            target,
                            direction,
                            Some(buffer_id),
                        )?;
                        self.apply_config_viewport_options_to_view(new_view_id);
                    } else {
                        let (_buf_id, view_id) = self.state.workspace.open_buffer_with_language_id(
                            uri,
                            &text,
                            base_revision,
                            language_id.as_deref(),
                        )?;
                        self.apply_config_viewport_options_to_view(view_id);
                    }
                    opened_buffers.push(buffer_id);
                }
                ViewAction::RenameBufferUri {
                    buffer_id,
                    new_uri,
                    language_id,
                } => {
                    self.state.workspace.rename_buffer_uri(
                        buffer_id,
                        new_uri,
                        language_id.as_deref(),
                    )?;
                }
                ViewAction::JumpTo {
                    target_view,
                    line,
                    column_byte,
                } => {
                    let target = target_view
                        .or_else(|| self.state.workspace.active_view_id())
                        .ok_or(HostError::NoActiveView)?;
                    let (buf_id, target_byte, next_viewport) = {
                        let view = self
                            .state
                            .workspace
                            .view(target)
                            .ok_or(CoreError::ViewNotFound(target))?;
                        let buf = self
                            .state
                            .workspace
                            .buffer(view.buffer_id)
                            .ok_or(CoreError::BufferNotFound(view.buffer_id))?;
                        let total_lines = buf.len_lines().max(1);
                        let clamped_line = line.min(total_lines.saturating_sub(1));
                        let line_start = buf.rope().line_to_byte(clamped_line);
                        let max_col = buf.line_content_byte_len(clamped_line).unwrap_or(0);
                        let byte = buf.clamp_byte_to_char_boundary(
                            line_start.saturating_add(column_byte.min(max_col)),
                        );
                        let mut vp = view.viewport;
                        if clamped_line < vp.scroll_line {
                            vp.scroll_line = clamped_line;
                        } else if vp.height_rows > 0
                            && clamped_line >= vp.scroll_line.saturating_add(vp.height_rows)
                        {
                            vp.scroll_line = clamped_line.saturating_sub(vp.height_rows / 2);
                        }
                        (view.buffer_id, byte, vp)
                    };
                    let tx = Transaction::builder(buf_id)
                        .target_view(target)
                        .origin(EditOrigin::Plugin(source_plugin_id.to_owned()))
                        .record_undo(false)
                        .set_selections(SelectionSet::single(Selection::cursor(target_byte)))
                        .viewport(next_viewport)
                        .build();
                    self.state.workspace.apply_transaction(tx)?;
                }
                ViewAction::Undo(view_id) => {
                    let target = view_id
                        .or_else(|| self.state.workspace.active_view_id())
                        .ok_or(HostError::NoActiveView)?;
                    let buffer_id = self
                        .state
                        .workspace
                        .view(target)
                        .map(|v| v.buffer_id);
                    if let Some(receipt) = self.state.workspace.undo(target)? {
                        if let Some(buf_id) = buffer_id {
                            report.wal_txs.push(CommittedWalTx {
                                buffer_id: buf_id,
                                from_rev: receipt.from_rev,
                                to_rev: receipt.to_rev,
                                kind: WalTxKind::Undo,
                            });
                        }
                        report.transactions.push(receipt.clone());
                        self.notify_transaction(&receipt, now_ms, report, next_depth)?;
                    }
                }
                ViewAction::Redo(view_id) => {
                    let target = view_id
                        .or_else(|| self.state.workspace.active_view_id())
                        .ok_or(HostError::NoActiveView)?;
                    let buffer_id = self
                        .state
                        .workspace
                        .view(target)
                        .map(|v| v.buffer_id);
                    if let Some(receipt) = self.state.workspace.redo(target)? {
                        if let Some(buf_id) = buffer_id {
                            report.wal_txs.push(CommittedWalTx {
                                buffer_id: buf_id,
                                from_rev: receipt.from_rev,
                                to_rev: receipt.to_rev,
                                kind: WalTxKind::Redo,
                            });
                        }
                        report.transactions.push(receipt.clone());
                        self.notify_transaction(&receipt, now_ms, report, next_depth)?;
                    }
                }
                ViewAction::CycleBuffer { target_view, delta } => {
                    let target = target_view
                        .or_else(|| self.state.workspace.active_view_id())
                        .ok_or(HostError::NoActiveView)?;
                    self.state.workspace.cycle_buffer(target, delta)?;
                }
                ViewAction::TabNew { buffer_id } => {
                    let had_buffers = !self.state.workspace.buffer_ids().is_empty();
                    let (_tab_id, view_id) = self.state.workspace.tab_new(buffer_id)?;
                    self.apply_config_viewport_options_to_view(view_id);
                    if !had_buffers && let Some(buf_id) = self.state.workspace.view(view_id).map(|v| v.buffer_id) {
                        opened_buffers.push(buf_id);
                    }
                }
                ViewAction::TabClose { tab_id } => {
                    self.state.workspace.tab_close(tab_id)?;
                }
                ViewAction::TabNext { count } => {
                    self.state.workspace.tab_next(count)?;
                }
                ViewAction::TabPrev { count } => {
                    self.state.workspace.tab_prev(count)?;
                }
                ViewAction::TabFocus(index) => {
                    self.state.workspace.tab_focus(index)?;
                }
                ViewAction::TabOnly => {
                    self.state.workspace.tab_only()?;
                }
                ViewAction::SetVirtualLines { target_view, lines } => {
                    let view = self.resolve_view_mut(target_view)?;
                    view.clear_virtual_lines();
                    for vline in lines {
                        view.add_virtual_line(vline);
                    }
                }
                ViewAction::AddFold { target_view, fold } => {
                    self.resolve_view_mut(target_view)?.add_fold(fold);
                }
                ViewAction::RemoveFold {
                    target_view,
                    start_line,
                } => {
                    self.resolve_view_mut(target_view)?.remove_fold(start_line);
                }
                ViewAction::ClearFolds { target_view } => {
                    self.resolve_view_mut(target_view)?.clear_folds();
                }
                ViewAction::SetClipboard(text) => {
                    self.state.clipboard_text = text.clone();
                    self.state.clipboard_outbox.push(text.clone());
                    if source_plugin_id != "clipboard" {
                        self.sync_clipboard_plugin_silent(&text);
                    }
                }
                ViewAction::UpdateViewportOptions {
                    target_view,
                    soft_wrap,
                    scrolloff,
                    relativenumber,
                } => {
                    let ids = match target_view {
                        Some(id) => vec![id],
                        None => self.state.workspace.view_ids(),
                    };
                    for id in ids {
                        if let Some(view) = self.state.workspace.view_mut(id) {
                            if let Some(val) = soft_wrap {
                                view.viewport.soft_wrap = val;
                            }
                            if let Some(val) = scrolloff {
                                view.viewport.scrolloff = val;
                            }
                            if let Some(val) = relativenumber {
                                view.viewport.relativenumber = val;
                            }
                        }
                    }
                }
            }
        }
        if had_view_actions {
            self.state
                .focus_router
                .sync_active_view(self.state.workspace.active_view_id());
        }
        for buffer_id in opened_buffers {
            self.notify_buffer_open(buffer_id, now_ms, report, next_depth)?;
        }

        if let Some(mode) = effects.mode_update
            && self.state.active_mode != mode
        {
            let had_pending = !self.state.keymap_resolver.pending_sequence().is_empty();
            self.state.active_mode = mode;
            self.state.keymap_resolver.clear_pending();
            if had_pending {
                self.notify_pending_keys(now_ms, report, next_depth)?;
            }
        }

        if effects.clear_pending_keys {
            self.state.keymap_resolver.clear_pending_sequence();
            if self
                .state
                .active_overlay
                .as_ref()
                .is_some_and(|o| o.id == WHICH_KEY_OVERLAY_ID)
                && effects.overlay_update.is_none()
            {
                self.state.active_overlay = None;
                self.state.overlay_owner = None;
                self.state.focus_router.pop_overlay();
                self.state.keymap_resolver.set_active_overlay_id(None);
            }
        }

        if let Some(op_update) = effects.pending_operator_update {
            let mapped = op_update.map(|spec| PendingOperator {
                plugin_id: source_plugin_id.to_owned(),
                operator: spec.operator,
                count: spec.count,
                register: spec.register,
                started_at_ms: now_ms,
            });
            self.state.keymap_resolver.set_pending_operator(mapped);
        }

        if let Some(status) = effects.status_message_update {
            self.state.status_message = status;
        }

        if let Some(next_cfg) = effects.config_update {
            self.apply_config_internal(
                next_cfg,
                Some(source_plugin_id),
                false,
                now_ms,
                report,
                next_depth,
            )?;
        }

        if let Some((resolved, tokens)) = next_theme {
            self.state.theme = resolved;
            self.state.config.theme = tokens;
        }

        if let Some(overlay_update) = effects.overlay_update {
            match overlay_update {
                OverlayUpdate::Set(spec) => {
                    if spec.captures_focus {
                        let target = match spec.kind {
                            OverlayKind::CommandLine => FocusTarget::CommandLine,
                            _ => FocusTarget::Overlay(spec.id.clone()),
                        };
                        self.state.focus_router.replace_or_push_overlay(target);
                        self.state
                            .keymap_resolver
                            .set_active_overlay_id(Some(spec.id.clone()));
                    } else {
                        self.state.focus_router.pop_overlay();
                        self.state.keymap_resolver.set_active_overlay_id(None);
                    }
                    self.state.active_overlay = Some(spec);
                    self.state.overlay_owner = Some(source_plugin_id.to_owned());
                }
                OverlayUpdate::Clear => {
                    self.state.active_overlay = None;
                    self.state.overlay_owner = None;
                    self.state.focus_router.pop_overlay();
                    self.state.keymap_resolver.set_active_overlay_id(None);
                }
            }
        }

        self.state
            .outbound_requests
            .extend(effects.system_requests);

        let new_focus = self.state.focus_router.current().clone();
        if new_focus != prev_focus {
            self.notify_focus_change(&prev_focus, &new_focus, now_ms, report, next_depth)?;
        }

        for (name, args) in effects.commands {
            self.dispatch_command_into(&name, &args, now_ms, report, next_depth)?;
        }

        let mut pending_replay = effects.replay_intents.into_iter();
        let mut replay_err: Option<HostError> = None;
        for intent in &mut pending_replay {
            if let Err(err) = self.dispatch_intent_into(intent, now_ms, report, next_depth) {
                replay_err = Some(err);
                break;
            }
        }
        if let Some(err) = replay_err {
            for remaining in pending_replay {
                if let EditIntent::Command { name, args } = remaining
                    && name == "mode_vim.macro_exit"
                {
                    let _ = self.dispatch_command_into(&name, &args, now_ms, report, 0);
                }
            }
            return Err(err);
        }

        Ok(())
    }

    fn resolve_view_mut(&mut self, target_view: Option<ViewId>) -> Result<&mut ViewState, HostError> {
        let target = target_view
            .or_else(|| self.state.workspace.active_view_id())
            .ok_or(HostError::NoActiveView)?;
        Ok(self
            .state
            .workspace
            .view_mut(target)
            .ok_or(CoreError::ViewNotFound(target))?)
    }

    fn clear_overlay_if_owned_by(
        &mut self,
        plugin_id: &str,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        if self.state.overlay_owner.as_deref() == Some(plugin_id) {
            let effects = PluginEffects {
                overlay_update: Some(OverlayUpdate::Clear),
                ..PluginEffects::default()
            };
            self.commit_effects(plugin_id, effects, now_ms, report, depth)?;
        }
        Ok(())
    }

    fn notify_enabled_plugins<F>(
        &mut self,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
        mut f: F,
    ) -> Result<(), HostError>
    where
        F: FnMut(&mut dyn Plugin, &mut PluginContext<'_>),
    {
        let count = self.plugins.len();
        for idx in 0..count {
            if !self.plugins.get(idx).is_some_and(|s| s.enabled) {
                continue;
            }
            self.invoke_slot(idx, |p, ctx| f(p, ctx), now_ms, report, depth)?;
        }
        Ok(())
    }

    fn notify_transaction(
        &mut self,
        receipt: &TransactionReceipt,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| p.on_transaction(receipt, ctx))
    }

    fn notify_buffer_open(
        &mut self,
        buffer_id: BufferId,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| p.on_buffer_open(buffer_id, ctx))
    }

    fn notify_buffer_save(
        &mut self,
        buffer_id: BufferId,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| p.on_buffer_save(buffer_id, ctx))
    }

    fn notify_buffer_close(
        &mut self,
        buffer_id: BufferId,
        uri: &Uri,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| {
            p.on_buffer_close(buffer_id, uri, ctx);
        })
    }

    fn notify_focus_change(
        &mut self,
        previous: &FocusTarget,
        current: &FocusTarget,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| {
            p.on_focus_change(previous, current, ctx);
        })
    }

    fn notify_timeout(
        &mut self,
        event: &TimeoutEvent,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| p.on_timeout(event, ctx))
    }

    fn notify_pending_keys(
        &mut self,
        now_ms: u64,
        report: &mut DispatchReport,
        depth: usize,
    ) -> Result<(), HostError> {
        let prefix = self.state.keymap_resolver.pending_sequence().to_vec();
        self.notify_enabled_plugins(now_ms, report, depth, |p, ctx| {
            p.on_pending_keys(&prefix, ctx);
        })
    }

    fn sync_plugin_states(&mut self) {
        self.state.plugin_states.clear();
        self.state.plugin_states.extend(
            self.plugins
                .iter()
                .map(|slot| (slot.plugin.id().to_owned(), slot.enabled)),
        );
    }

    fn apply_config_viewport_options_to_view(&mut self, view_id: ViewId) {
        let ui = UiSettings::from_config(&self.state.config);
        if let Some(view) = self.state.workspace.view_mut(view_id) {
            view.viewport.soft_wrap = ui.soft_wrap;
            view.viewport.scrolloff = ui.scrolloff;
            view.viewport.relativenumber = ui.relativenumber;
        }
    }

    fn resolve_enabled_for_transition(
        id: &str,
        prev_config: &ConfigFile,
        next_config: &ConfigFile,
        was_enabled: bool,
        default_enabled: bool,
    ) -> bool {
        if next_config.disabled_plugins.iter().any(|p| p == id) {
            return false;
        }
        if next_config.enabled_plugins.iter().any(|p| p == id) {
            return true;
        }
        let was_explicit = prev_config.disabled_plugins.iter().any(|p| p == id)
            || prev_config.enabled_plugins.iter().any(|p| p == id);
        if was_explicit {
            default_enabled
        } else {
            was_enabled
        }
    }

    fn resolve_enabled_for(&self, id: &str, default_enabled: bool) -> bool {
        if self.state.config.disabled_plugins.iter().any(|p| p == id) {
            return false;
        }
        if self.state.config.enabled_plugins.iter().any(|p| p == id) {
            return true;
        }
        default_enabled
    }

    fn rebuild_keymaps(&mut self) -> Result<(), HostError> {
        let (leader_chords, localleader_chords) = resolve_leader_chords_from_settings(
            self.state.config.plugin_settings.get("command_palette"),
        );
        let mut entries = Vec::new();

        for rec in &self.state.overlay_keymaps {
            entries.push(KeymapEntry {
                source: KeymapSource::Overlay(rec.overlay_id.clone()),
                mode: rec.binding.mode.clone(),
                sequence: parse_key_sequence_with_leaders(
                    &rec.binding.sequence,
                    &leader_chords,
                    &localleader_chords,
                )?,
                command: rec.binding.command.clone(),
                args: rec.binding.args.clone(),
            });
        }

        for kb in &self.state.config.keymaps {
            entries.push(KeymapEntry {
                source: KeymapSource::User,
                mode: kb.mode.clone(),
                sequence: parse_key_sequence_with_leaders(
                    &kb.sequence,
                    &leader_chords,
                    &localleader_chords,
                )?,
                command: kb.command.clone(),
                args: kb.args.clone(),
            });
        }

        for slot in &self.plugins {
            if !slot.enabled {
                continue;
            }
            let plugin_id = slot.plugin.id().to_owned();
            for kb in slot.plugin.default_keymaps() {
                entries.push(KeymapEntry {
                    source: KeymapSource::Plugin {
                        plugin_id: plugin_id.clone(),
                    },
                    mode: kb.mode,
                    sequence: parse_key_sequence_with_leaders(
                        &kb.sequence,
                        &leader_chords,
                        &localleader_chords,
                    )?,
                    command: kb.command,
                    args: kb.args,
                });
            }
        }

        self.state
            .keymap_resolver
            .set_leader_prefixes(vec![leader_chords, localleader_chords]);
        self.state.active_keymaps_cache = entries.clone();
        self.state.keymap_resolver.set_entries(entries);
        self.rebuild_command_catalog();
        Ok(())
    }

    fn rebuild_command_catalog(&mut self) {
        let mut catalog: Vec<CommandDescriptor> = Vec::new();
        for slot in &self.plugins {
            if !slot.enabled {
                continue;
            }
            for cmd in slot.plugin.commands() {
                if !catalog.iter().any(|existing| existing.id == cmd.id) {
                    catalog.push(cmd);
                }
            }
        }
        let colorscheme_list = CommandDescriptor {
            id: "colorscheme.list".to_owned(),
            title: "List Colorschemes".to_owned(),
            category: "Theme".to_owned(),
        };
        if !catalog.iter().any(|c| c.id == colorscheme_list.id) {
            catalog.push(colorscheme_list);
        }
        for cmd in &self.state.extra_commands {
            if !catalog.iter().any(|c| c.id == cmd.id) {
                catalog.push(cmd.clone());
            }
        }
        self.state.registered_commands_cache = catalog;
    }
}

pub(crate) fn wal_kind_for_tx(tx: &Transaction) -> WalTxKind {
    WalTxKind::Apply {
        origin: tx.origin.clone(),
        changes: tx.changes.clone(),
        selection_update: tx.selection_update.clone(),
        viewport_update: tx.viewport_update,
        record_undo: tx.record_undo,
        mark_dirty: tx.mark_dirty,
        base_revision_update: tx.base_revision_update.clone(),
    }
}
