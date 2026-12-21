use crate::context::PluginContext;
use crate::plugin::{Plugin, PluginDispatch};
use slimvim_core::{
    EditOrigin, Selection, SelectionSet, TextChange, Transaction, apply_signed_shift,
};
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

        let rope = buf.rope();
        let mut captured = Vec::new();
        for sel in view.selections().selections() {
            let start = buf.clamp_byte_to_char_boundary(sel.start());
            let end = buf.clamp_byte_to_char_boundary(sel.end()).max(start);
            if start < end {
                let s_char = rope.byte_to_char(start);
                let e_char = rope.byte_to_char(end);
                captured.push(rope.slice(s_char..e_char).to_string());
            }
        }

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

        let sels = view.selections();
        let mut changes = Vec::new();
        let mut next_sels = Vec::with_capacity(sels.selections().len());
        let mut shift: isize = 0;

        for sel in sels.selections() {
            let start = buf.clamp_byte_to_char_boundary(sel.start());
            let end = buf.clamp_byte_to_char_boundary(sel.end()).max(start);
            let new_cursor = apply_signed_shift(start, shift);
            next_sels.push(Selection::cursor(new_cursor));
            if start < end {
                changes.push(TextChange::new(start, end, ""));
                let removed = isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
                shift = shift.saturating_sub(removed);
            }
        }

        if changes.is_empty() {
            return;
        }

        let tx = Transaction::builder(buf.id())
            .target_view(view.id)
            .origin(EditOrigin::Plugin(self.id().to_owned()))
            .changes(changes)
            .set_selections(SelectionSet::from_vec(next_sels, sels.primary_index()))
            .build();
        ctx.queue_transaction(tx);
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
        let sel_slice = sels.selections();
        let distribute = self.segments.len() == sel_slice.len() && self.segments.len() > 1;

        let mut changes = Vec::with_capacity(sel_slice.len());
        let mut next_sels = Vec::with_capacity(sel_slice.len());
        let mut shift: isize = 0;

        for (idx, sel) in sel_slice.iter().enumerate() {
            let inserted = if distribute {
                self.segments
                    .get(idx)
                    .map_or(self.text.as_str(), String::as_str)
            } else {
                self.text.as_str()
            };
            let start = buf.clamp_byte_to_char_boundary(sel.start());
            let end = buf.clamp_byte_to_char_boundary(sel.end()).max(start);
            changes.push(TextChange::new(start, end, inserted));

            let new_start = apply_signed_shift(start, shift);
            let new_cursor = new_start.saturating_add(inserted.len());
            next_sels.push(Selection::cursor(new_cursor));

            let old_len = isize::try_from(end.saturating_sub(start)).unwrap_or(isize::MAX);
            let new_len = isize::try_from(inserted.len()).unwrap_or(isize::MAX);
            shift = shift.saturating_add(new_len.saturating_sub(old_len));
        }

        let tx = Transaction::builder(buf.id())
            .target_view(view.id)
            .origin(EditOrigin::Plugin(self.id().to_owned()))
            .changes(changes)
            .set_selections(SelectionSet::from_vec(next_sels, sels.primary_index()))
            .build();
        ctx.queue_transaction(tx);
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

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "clipboard.copy" => {
                if self.copy_active_selections(ctx) {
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
