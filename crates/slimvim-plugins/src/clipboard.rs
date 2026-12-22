use crate::context::{PluginContext, ViewAction};
use crate::plugin::{CommandDescriptor, Plugin, PluginDispatch, build_selection_replacement_tx};
use slimvim_core::EditOrigin;
use slimvim_protocol::KeymapBinding;

/// Toggleable clipboard plugin supporting copy/cut/paste across single and multi-cursor selections.
#[derive(Debug, Default)]
pub struct ClipboardPlugin {
    text: String,
    segments: Vec<String>,
}

impl ClipboardPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    fn copy_active_selections(&mut self, ctx: &PluginContext<'_>) -> bool {
        let Some(buf) = ctx.active_buffer() else {
            return false;
        };
        let Some(view) = ctx.active_view() else {
            return false;
        };

        let captured = view.selections().extract_segments(buf);
        if captured.is_empty() {
            return false;
        }
        self.text = captured.join("\n");
        self.segments = captured;
        true
    }

    fn cut_active_selections(&mut self, ctx: &mut PluginContext<'_>) {
        if !self.copy_active_selections(ctx) {
            return;
        }
        let Some(buf) = ctx.active_buffer() else {
            return;
        };
        let Some(view) = ctx.active_view() else {
            return;
        };

        let Some(tx) = build_selection_replacement_tx(
            buf.id(),
            view.id,
            buf.rope(),
            view.selections(),
            EditOrigin::Plugin(self.id().to_owned()),
            true,
            |_| "",
        ) else {
            return;
        };

        ctx.queue_transaction(tx);
        ctx.queue_view_action(ViewAction::SetClipboard(self.text.clone()));
    }

    fn paste_into_active_selections(&mut self, args: &[String], ctx: &mut PluginContext<'_>) {
        if let Some(host_text) = args.first() {
            self.text = host_text.clone();
            self.segments = vec![host_text.clone()];
        }
        if self.text.is_empty() {
            return;
        }

        let Some(buf) = ctx.active_buffer() else {
            return;
        };
        let Some(view) = ctx.active_view() else {
            return;
        };

        let sels = view.selections();
        let distribute =
            self.segments.len() == sels.selections().len() && self.segments.len() > 1;
        let text = &self.text;
        let segments = &self.segments;

        if let Some(tx) = build_selection_replacement_tx(
            buf.id(),
            view.id,
            buf.rope(),
            sels,
            EditOrigin::Plugin(self.id().to_owned()),
            false,
            |idx| {
                if distribute {
                    segments.get(idx).map_or(text.as_str(), String::as_str)
                } else {
                    text.as_str()
                }
            },
        ) {
            ctx.queue_transaction(tx);
        }
    }
}

impl Plugin for ClipboardPlugin {
    fn id(&self) -> &'static str {
        "clipboard"
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        vec![
            KeymapBinding {
                mode: "touch".to_owned(),
                sequence: "<C-c>".to_owned(),
                command: "clipboard.copy".to_owned(),
                args: Vec::new(),
            },
            KeymapBinding {
                mode: "touch".to_owned(),
                sequence: "<C-x>".to_owned(),
                command: "clipboard.cut".to_owned(),
                args: Vec::new(),
            },
            KeymapBinding {
                mode: "touch".to_owned(),
                sequence: "<C-v>".to_owned(),
                command: "clipboard.paste".to_owned(),
                args: Vec::new(),
            },
        ]
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![
            CommandDescriptor {
                id: "clipboard.copy".to_owned(),
                title: "Copy Selection".to_owned(),
                category: "Edit".to_owned(),
            },
            CommandDescriptor {
                id: "clipboard.cut".to_owned(),
                title: "Cut Selection".to_owned(),
                category: "Edit".to_owned(),
            },
            CommandDescriptor {
                id: "clipboard.paste".to_owned(),
                title: "Paste Clipboard".to_owned(),
                category: "Edit".to_owned(),
            },
        ]
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "clipboard.copy" => {
                if self.copy_active_selections(ctx) {
                    ctx.queue_view_action(ViewAction::SetClipboard(self.text.clone()));
                    ctx.set_status_message(Some(format!("copied {} bytes", self.text.len())));
                }
                PluginDispatch::Handled
            }
            "clipboard.cut" => {
                self.cut_active_selections(ctx);
                PluginDispatch::Handled
            }
            "clipboard.paste" => {
                self.paste_into_active_selections(args, ctx);
                PluginDispatch::Handled
            }
            "clipboard.set" => {
                let next = args.first().cloned().unwrap_or_default();
                self.text = next.clone();
                self.segments = if next.is_empty() {
                    Vec::new()
                } else {
                    vec![next]
                };
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }
}
