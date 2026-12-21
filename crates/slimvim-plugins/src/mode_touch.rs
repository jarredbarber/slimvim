use crate::context::PluginContext;
use crate::host::FocusTarget;
use crate::plugin::{
    Plugin, PluginDispatch, build_text_intent_outcome, queue_text_intent_outcome,
};
use slimvim_core::{EditIntent, EditOrigin, TextIntent};

/// Toggleable modeless plugin translating `EditIntent::Text(TextIntent)` directly
/// into atomic `Transaction`s and `ViewAction`s for `DomTouchView` / IME input.
#[derive(Debug, Default)]
pub struct ModeTouchPlugin;

impl ModeTouchPlugin {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn handle_text_intent(
        &self,
        text_intent: &TextIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        let Some(view) = ctx.active_view() else {
            return PluginDispatch::Pass;
        };
        let Some(buf) = ctx.active_buffer() else {
            return PluginDispatch::Pass;
        };

        let outcome = build_text_intent_outcome(
            view.buffer_id,
            view.id,
            buf.rope(),
            view.selections(),
            EditOrigin::Plugin(self.id().to_owned()),
            text_intent,
        );
        queue_text_intent_outcome(outcome, ctx)
    }
}

impl Plugin for ModeTouchPlugin {
    fn id(&self) -> &'static str {
        "mode_touch"
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if !matches!(ctx.focus_target(), FocusTarget::BufferView(_)) {
            return PluginDispatch::Pass;
        }
        match intent {
            EditIntent::Text(text_intent) => self.handle_text_intent(text_intent, ctx),
            EditIntent::KeyChord(_) | EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        _args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "mode_touch.activate" => {
                ctx.set_mode("touch");
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }
}
