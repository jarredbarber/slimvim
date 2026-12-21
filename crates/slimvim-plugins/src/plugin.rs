use crate::context::PluginContext;
use crate::host::FocusTarget;
use crate::keymap::PendingOperator;
use slimvim_core::{EditIntent, KeyChord, TransactionReceipt};
use slimvim_protocol::{KeymapBinding, RequestId, SystemResponse};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginDispatch {
    Handled,
    Pending,
    Pass,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDescriptor {
    pub id: String,
    pub default_enabled: bool,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginState {
    pub descriptor: PluginDescriptor,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeoutEvent {
    pub expired_sequence: Vec<KeyChord>,
    pub expired_operator: Option<PendingOperator>,
}

pub trait Plugin {
    fn id(&self) -> &'static str;

    fn default_enabled(&self) -> bool {
        true
    }

    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: self.id().to_owned(),
            default_enabled: self.default_enabled(),
            description: String::new(),
        }
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        Vec::new()
    }

    fn on_register(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_enable(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_disable(&mut self, _ctx: &mut PluginContext<'_>) {}
    fn on_config_change(
        &mut self,
        _settings: Option<&serde_json::Value>,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn handle_intent(&mut self, _intent: &EditIntent, _ctx: &mut PluginContext<'_>) -> PluginDispatch {
        PluginDispatch::Pass
    }
    fn handle_command(
        &mut self,
        _name: &str,
        _args: &[String],
        _ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        PluginDispatch::Pass
    }
    fn on_transaction(&mut self, _receipt: &TransactionReceipt, _ctx: &mut PluginContext<'_>) {}
    fn on_system_response(
        &mut self,
        _id: Option<&RequestId>,
        _response: &SystemResponse,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn on_focus_change(
        &mut self,
        _previous: &FocusTarget,
        _current: &FocusTarget,
        _ctx: &mut PluginContext<'_>,
    ) {
    }
    fn on_timeout(&mut self, _event: &TimeoutEvent, _ctx: &mut PluginContext<'_>) {}
}

pub(crate) const fn apply_signed_shift(base: usize, shift: isize) -> usize {
    if shift >= 0 {
        base.saturating_add(shift.unsigned_abs())
    } else {
        base.saturating_sub(shift.unsigned_abs())
    }
}
