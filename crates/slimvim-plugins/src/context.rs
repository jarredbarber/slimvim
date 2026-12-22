use crate::host::FocusTarget;
use crate::keymap::{KeymapEntry, PendingOperator, PendingOperatorSpec};
use crate::plugin::CommandDescriptor;
use crate::theme::ResolvedTheme;
use serde::{Deserialize, Serialize};
use slimvim_core::{
    Buffer, BufferId, EditIntent, FoldRange, SplitDirection, TabId, Transaction, ViewId,
    ViewState, VirtualLine, Workspace,
};
use slimvim_protocol::{
    BaseRevision, ConfigFile, RequestId, SystemRequest, SystemRequestEnvelope, ThemeTokens, Uri,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewAction {
    Focus(ViewId),
    Split {
        target_view: Option<ViewId>,
        direction: SplitDirection,
        buffer_id: Option<BufferId>,
    },
    Close(ViewId),
    Open {
        uri: Uri,
        text: String,
        base_revision: Option<BaseRevision>,
        language_id: Option<String>,
    },
    OpenInSplit {
        direction: SplitDirection,
        uri: Uri,
        text: String,
        base_revision: Option<BaseRevision>,
        language_id: Option<String>,
    },
    RenameBufferUri {
        buffer_id: BufferId,
        new_uri: Uri,
        language_id: Option<String>,
    },
    JumpTo {
        target_view: Option<ViewId>,
        /// 0-based logical line index (clamped to valid buffer lines).
        line: usize,
        /// 0-based UTF-8 byte column within the line (clamped to line end & char boundary).
        column_byte: usize,
    },
    Undo(Option<ViewId>),
    Redo(Option<ViewId>),
    CycleBuffer {
        target_view: Option<ViewId>,
        delta: isize,
    },
    TabNew {
        buffer_id: Option<BufferId>,
    },
    TabClose {
        tab_id: Option<TabId>,
    },
    TabNext {
        count: usize,
    },
    TabPrev {
        count: usize,
    },
    TabFocus(usize),
    TabOnly,
    SetVirtualLines {
        target_view: Option<ViewId>,
        lines: Vec<VirtualLine>,
    },
    AddFold {
        target_view: Option<ViewId>,
        fold: FoldRange,
    },
    RemoveFold {
        target_view: Option<ViewId>,
        start_line: usize,
    },
    ClearFolds {
        target_view: Option<ViewId>,
    },
    SetClipboard(String),
    UpdateViewportOptions {
        target_view: Option<ViewId>,
        soft_wrap: Option<bool>,
        scrolloff: Option<usize>,
        relativenumber: Option<bool>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    CommandLine,
    Picker,
    Modal,
    Popup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlaySpec {
    pub id: String,
    pub kind: OverlayKind,
    pub title: String,
    pub prompt: String,
    pub input: String,
    pub items: Vec<OverlayItem>,
    pub selected_index: usize,
    pub captures_focus: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayUpdate {
    Set(OverlaySpec),
    Clear,
}

#[derive(Debug, Default)]
pub(crate) struct PluginEffects {
    pub transactions: Vec<Transaction>,
    pub view_actions: Vec<ViewAction>,
    pub overlay_update: Option<OverlayUpdate>,
    pub mode_update: Option<String>,
    pub pending_operator_update: Option<Option<PendingOperatorSpec>>,
    pub status_message_update: Option<Option<String>>,
    pub theme_update: Option<ThemeTokens>,
    pub config_update: Option<ConfigFile>,
    pub system_requests: Vec<SystemRequestEnvelope>,
    pub replay_intents: Vec<EditIntent>,
    pub commands: Vec<(String, Vec<String>)>,
    pub clear_pending_keys: bool,
}

pub struct PluginContext<'a> {
    plugin_id: &'a str,
    workspace: &'a Workspace,
    active_mode: &'a str,
    clipboard_text: &'a str,
    theme: &'a ResolvedTheme,
    config: &'a ConfigFile,
    plugin_states: &'a [(String, bool)],
    registered_commands: &'a [CommandDescriptor],
    active_keymaps: &'a [KeymapEntry],
    focus_target: &'a FocusTarget,
    pending_operator: Option<&'a PendingOperator>,
    active_overlay: Option<&'a OverlaySpec>,
    settings: Option<&'a serde_json::Value>,
    next_request_id: &'a mut u64,
    effects: PluginEffects,
}

impl<'a> PluginContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        plugin_id: &'a str,
        workspace: &'a Workspace,
        active_mode: &'a str,
        clipboard_text: &'a str,
        theme: &'a ResolvedTheme,
        config: &'a ConfigFile,
        plugin_states: &'a [(String, bool)],
        registered_commands: &'a [CommandDescriptor],
        active_keymaps: &'a [KeymapEntry],
        focus_target: &'a FocusTarget,
        pending_operator: Option<&'a PendingOperator>,
        active_overlay: Option<&'a OverlaySpec>,
        settings: Option<&'a serde_json::Value>,
        next_request_id: &'a mut u64,
    ) -> Self {
        Self {
            plugin_id,
            workspace,
            active_mode,
            clipboard_text,
            theme,
            config,
            plugin_states,
            registered_commands,
            active_keymaps,
            focus_target,
            pending_operator,
            active_overlay,
            settings,
            next_request_id,
            effects: PluginEffects::default(),
        }
    }

    pub(crate) fn into_effects(self) -> PluginEffects {
        self.effects
    }

    #[must_use]
    pub const fn workspace(&self) -> &Workspace {
        self.workspace
    }

    #[must_use]
    pub fn active_buffer(&self) -> Option<&Buffer> {
        self.workspace
            .active_view()
            .and_then(|view| self.workspace.buffer(view.buffer_id))
    }

    #[must_use]
    pub fn active_view(&self) -> Option<&ViewState> {
        self.workspace.active_view()
    }

    #[must_use]
    pub const fn active_mode(&self) -> &str {
        self.active_mode
    }

    #[must_use]
    pub const fn clipboard_text(&self) -> &str {
        self.clipboard_text
    }

    #[must_use]
    pub const fn theme(&self) -> &ResolvedTheme {
        self.theme
    }

    #[must_use]
    pub const fn config(&self) -> &ConfigFile {
        self.config
    }

    #[must_use]
    pub fn is_plugin_enabled(&self, id: &str) -> Option<bool> {
        self.plugin_states
            .iter()
            .find(|(plugin_id, _)| plugin_id == id)
            .map(|(_, enabled)| *enabled)
    }

    #[must_use]
    pub const fn focus_target(&self) -> &FocusTarget {
        self.focus_target
    }

    #[must_use]
    pub const fn pending_operator(&self) -> Option<&PendingOperator> {
        self.pending_operator
    }

    #[must_use]
    pub const fn active_overlay(&self) -> Option<&OverlaySpec> {
        self.active_overlay
    }

    #[must_use]
    pub const fn settings(&self) -> Option<&serde_json::Value> {
        self.settings
    }

    #[must_use]
    pub const fn plugin_id(&self) -> &str {
        self.plugin_id
    }

    #[must_use]
    pub const fn registered_commands(&self) -> &[CommandDescriptor] {
        self.registered_commands
    }

    #[must_use]
    pub const fn active_keymaps(&self) -> &[KeymapEntry] {
        self.active_keymaps
    }

    pub fn queue_transaction(&mut self, tx: Transaction) {
        self.effects.transactions.push(tx);
    }

    pub fn queue_view_action(&mut self, action: ViewAction) {
        self.effects.view_actions.push(action);
    }

    pub fn set_overlay(&mut self, overlay: OverlaySpec) {
        self.effects.overlay_update = Some(OverlayUpdate::Set(overlay));
    }

    pub fn clear_overlay(&mut self) {
        self.effects.overlay_update = Some(OverlayUpdate::Clear);
    }

    pub fn set_mode(&mut self, mode: impl Into<String>) {
        self.effects.mode_update = Some(mode.into());
    }

    pub fn set_pending_operator(&mut self, op: Option<PendingOperatorSpec>) {
        self.effects.pending_operator_update = Some(op);
    }

    pub fn set_status_message(&mut self, message: Option<String>) {
        self.effects.status_message_update = Some(message);
    }

    pub fn set_theme(&mut self, tokens: ThemeTokens) {
        self.effects.theme_update = Some(tokens);
    }

    pub fn set_config(&mut self, config: ConfigFile) {
        self.effects.config_update = Some(config);
    }

    pub fn send_system_request(&mut self, request: SystemRequest) -> RequestId {
        let id = RequestId::Number(*self.next_request_id);
        *self.next_request_id = self.next_request_id.saturating_add(1);
        self.effects
            .system_requests
            .push(SystemRequestEnvelope::new(id.clone(), request));
        id
    }

    pub fn cancel_system_request(&mut self, target_id: RequestId) -> RequestId {
        self.send_system_request(SystemRequest::Cancel { target_id })
    }

    pub fn queue_replay_intents(&mut self, intents: impl IntoIterator<Item = EditIntent>) {
        self.effects.replay_intents.extend(intents);
    }

    pub fn queue_command(&mut self, name: impl Into<String>, args: Vec<String>) {
        self.effects.commands.push((name.into(), args));
    }

    pub fn clear_pending_keys(&mut self) {
        self.effects.clear_pending_keys = true;
    }
}
