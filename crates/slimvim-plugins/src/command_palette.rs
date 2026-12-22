use crate::context::{OverlayItem, OverlayKind, OverlaySpec, PluginContext};
use crate::fuzzy::{FuzzyScratch, PreparedCandidate, PreparedQuery};
use crate::host::FocusTarget;
use crate::keymap::{
    KeymapEntry, KeymapSource, format_key_chord, format_key_sequence, parse_literal_key_sequence,
};
use crate::plugin::{CommandDescriptor, Plugin, PluginDispatch, clamp_index_delta, wrap_index_delta};
use slimvim_core::{DeleteDirection, EditIntent, KeyChord, KeyCode, KeyModifiers, TextIntent};
use slimvim_protocol::KeymapBinding;

pub const COMMAND_PALETTE_OVERLAY_ID: &str = "command_palette.overlay";
pub const WHICH_KEY_OVERLAY_ID: &str = "which_key.overlay";

const DEFAULT_LEADER: &str = "<Space>";
const DEFAULT_LOCALLEADER: &str = "\\";
const MAX_PALETTE_ITEMS: usize = 200;

/// Parse a literal leader key sequence from config, falling back to `fallback` if invalid or recursive.
pub(crate) fn parse_leader_setting(raw: &str, fallback: KeyChord) -> Vec<KeyChord> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return vec![fallback];
    }
    match parse_literal_key_sequence(trimmed) {
        Ok(chords) if !chords.is_empty() => chords,
        _ => vec![fallback],
    }
}

/// Resolve configured `(leader, localleader)` chord sequences from `plugin_settings.command_palette`.
#[must_use]
pub(crate) fn resolve_leader_chords_from_settings(
    settings: Option<&serde_json::Value>,
) -> (Vec<KeyChord>, Vec<KeyChord>) {
    let obj = settings.and_then(serde_json::Value::as_object);
    let leader_raw = obj
        .and_then(|m| m.get("leader"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(DEFAULT_LEADER);
    let local_raw = obj
        .and_then(|m| m.get("localleader"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(DEFAULT_LOCALLEADER);

    let default_space = KeyChord {
        key: KeyCode::Char(' '),
        modifiers: KeyModifiers::default(),
    };
    let default_backslash = KeyChord {
        key: KeyCode::Char('\\'),
        modifiers: KeyModifiers::default(),
    };

    (
        parse_leader_setting(leader_raw, default_space),
        parse_leader_setting(local_raw, default_backslash),
    )
}

/// Command Palette (`Cmd+K` / `Ctrl+K` / `<leader> p`) and `<leader>`/`<localleader>` Which-Key popup plugin.
#[derive(Debug)]
pub struct CommandPalettePlugin {
    leader: String,
    localleader: String,
    which_key_enabled: bool,
    palette_open: bool,
    query: String,
    selected_index: usize,
    visible_commands: Vec<String>,
    which_key_prefix: Vec<KeyChord>,
    which_key_items: Vec<OverlayItem>,
    which_key_chords: Vec<KeyChord>,
    which_key_selected: usize,
}

impl Default for CommandPalettePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPalettePlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            leader: DEFAULT_LEADER.to_owned(),
            localleader: DEFAULT_LOCALLEADER.to_owned(),
            which_key_enabled: true,
            palette_open: false,
            query: String::new(),
            selected_index: 0,
            visible_commands: Vec::new(),
            which_key_prefix: Vec::new(),
            which_key_items: Vec::new(),
            which_key_chords: Vec::new(),
            which_key_selected: 0,
        }
    }

    #[must_use]
    pub const fn is_palette_open(&self) -> bool {
        self.palette_open
    }

    fn has_palette_focus(&self, ctx: &PluginContext<'_>) -> bool {
        self.palette_open
            && matches!(ctx.focus_target(), FocusTarget::Overlay(id) if id == COMMAND_PALETTE_OVERLAY_ID)
    }

    fn open_palette(&mut self, ctx: &mut PluginContext<'_>) {
        self.which_key_prefix.clear();
        self.which_key_items.clear();
        self.which_key_chords.clear();
        self.which_key_selected = 0;
        ctx.clear_pending_keys();
        self.palette_open = true;
        self.query.clear();
        self.selected_index = 0;
        self.refresh_palette(ctx);
    }

    fn close_palette(&mut self, ctx: &mut PluginContext<'_>) {
        self.palette_open = false;
        self.query.clear();
        self.selected_index = 0;
        self.visible_commands.clear();
        if ctx
            .active_overlay()
            .is_some_and(|o| o.id == COMMAND_PALETTE_OVERLAY_ID)
        {
            ctx.clear_overlay();
        }
    }

    fn move_palette_selection(&mut self, delta: isize, wrap: bool, ctx: &mut PluginContext<'_>) {
        if !self.palette_open || self.visible_commands.is_empty() {
            return;
        }
        let len = self.visible_commands.len();
        self.selected_index = if wrap {
            wrap_index_delta(self.selected_index, len, delta)
        } else {
            clamp_index_delta(self.selected_index, len, delta)
        };
        self.refresh_palette(ctx);
    }

    fn confirm_palette(&mut self, ctx: &mut PluginContext<'_>) {
        let selected_id = self.visible_commands.get(self.selected_index).cloned();
        self.close_palette(ctx);
        if let Some(cmd_id) = selected_id {
            ctx.queue_command(cmd_id, Vec::new());
        }
    }

    fn refresh_palette(&mut self, ctx: &mut PluginContext<'_>) {
        if !self.palette_open {
            return;
        }

        let active_mode = ctx.active_mode();
        let keymaps = ctx.active_keymaps();
        let commands = ctx.registered_commands();

        let mut rows: Vec<(i64, &CommandDescriptor, Option<String>)> =
            Vec::with_capacity(commands.len());
        let prepared = PreparedQuery::new(&self.query);
        let mut scratch = FuzzyScratch::default();

        for cmd in commands {
            let binding = best_binding_label_for_command(&cmd.id, active_mode, keymaps);
            if prepared.is_empty() {
                rows.push((0, cmd, binding));
            } else {
                let haystack = match &binding {
                    Some(b) => format!("{} {} {} {b}", cmd.category, cmd.title, cmd.id),
                    None => format!("{} {} {}", cmd.category, cmd.title, cmd.id),
                };
                if let Some((score, _)) =
                    PreparedCandidate::new(&haystack).match_query(&prepared, &mut scratch)
                {
                    rows.push((score, cmd, binding));
                }
            }
        }

        if prepared.is_empty() {
            rows.sort_by(|a, b| {
                a.1.category
                    .cmp(&b.1.category)
                    .then_with(|| a.1.title.cmp(&b.1.title))
                    .then_with(|| a.1.id.cmp(&b.1.id))
            });
        } else {
            rows.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.category.cmp(&b.1.category))
                    .then_with(|| a.1.title.cmp(&b.1.title))
                    .then_with(|| a.1.id.cmp(&b.1.id))
            });
        }

        let mut items = Vec::with_capacity(rows.len().min(MAX_PALETTE_ITEMS));
        let mut visible_ids = Vec::with_capacity(rows.len().min(MAX_PALETTE_ITEMS));
        for (_, cmd, binding) in rows.into_iter().take(MAX_PALETTE_ITEMS) {
            items.push(OverlayItem {
                id: cmd.id.clone(),
                label: format!("{}: {}", cmd.category, cmd.title),
                detail: Some(binding.unwrap_or_else(|| cmd.id.clone())),
            });
            visible_ids.push(cmd.id.clone());
        }

        if items.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.min(items.len().saturating_sub(1));
        }
        self.visible_commands = visible_ids;

        ctx.set_overlay(OverlaySpec {
            id: COMMAND_PALETTE_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Picker,
            title: "Command Palette".to_owned(),
            prompt: "> ".to_owned(),
            input: self.query.clone(),
            items,
            selected_index: self.selected_index,
            captures_focus: true,
        });
    }

    fn clear_which_key_state(&mut self, ctx: &mut PluginContext<'_>) {
        self.which_key_prefix.clear();
        self.which_key_items.clear();
        self.which_key_chords.clear();
        self.which_key_selected = 0;
        if ctx
            .active_overlay()
            .is_some_and(|o| o.id == WHICH_KEY_OVERLAY_ID)
        {
            ctx.clear_overlay();
        }
    }

    fn refresh_which_key(&self, ctx: &mut PluginContext<'_>) {
        if self.which_key_items.is_empty() {
            return;
        }
        let prefix_str = format_key_sequence(&self.which_key_prefix);
        let selected = self
            .which_key_selected
            .min(self.which_key_items.len().saturating_sub(1));
        ctx.set_overlay(OverlaySpec {
            id: WHICH_KEY_OVERLAY_ID.to_owned(),
            kind: OverlayKind::Modal,
            title: format!("Keys: {prefix_str}"),
            prompt: "Press next key · Esc to cancel".to_owned(),
            input: String::new(),
            items: self.which_key_items.clone(),
            selected_index: selected,
            captures_focus: false,
        });
    }

    fn leader_chords(&self) -> (Vec<KeyChord>, Vec<KeyChord>) {
        let default_space = KeyChord {
            key: KeyCode::Char(' '),
            modifiers: KeyModifiers::default(),
        };
        let default_backslash = KeyChord {
            key: KeyCode::Char('\\'),
            modifiers: KeyModifiers::default(),
        };
        (
            parse_leader_setting(&self.leader, default_space),
            parse_leader_setting(&self.localleader, default_backslash),
        )
    }
}

impl Plugin for CommandPalettePlugin {
    fn id(&self) -> &'static str {
        "command_palette"
    }

    fn default_keymaps(&self) -> Vec<KeymapBinding> {
        let mut bindings = Vec::new();
        for mode in ["normal", "visual", "insert"] {
            bindings.push(KeymapBinding {
                mode: mode.to_owned(),
                sequence: "<M-k>".to_owned(),
                command: "palette.toggle".to_owned(),
                args: Vec::new(),
            });
            bindings.push(KeymapBinding {
                mode: mode.to_owned(),
                sequence: "<C-k>".to_owned(),
                command: "palette.toggle".to_owned(),
                args: Vec::new(),
            });
        }
        for (seq, cmd) in [
            ("<leader> p", "palette.open"),
            ("<leader> n", "vim.enew"),
            ("<leader> w", "vim.write"),
            ("<localleader> h", "lsp.hover"),
            ("<localleader> d", "lsp.goto_definition"),
            ("<localleader> c", "colorscheme.list"),
        ] {
            bindings.push(KeymapBinding {
                mode: "normal".to_owned(),
                sequence: seq.to_owned(),
                command: cmd.to_owned(),
                args: Vec::new(),
            });
        }
        bindings
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![CommandDescriptor {
            id: "palette.open".to_owned(),
            title: "Open Command Palette".to_owned(),
            category: "Palette".to_owned(),
        }]
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) {
        self.palette_open = false;
        self.query.clear();
        self.selected_index = 0;
        self.visible_commands.clear();
        self.clear_which_key_state(ctx);
    }

    fn on_config_change(
        &mut self,
        settings: Option<&serde_json::Value>,
        ctx: &mut PluginContext<'_>,
    ) {
        let obj = settings.and_then(serde_json::Value::as_object);
        self.leader = obj
            .and_then(|m| m.get("leader"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_LEADER)
            .to_owned();
        self.localleader = obj
            .and_then(|m| m.get("localleader"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_LOCALLEADER)
            .to_owned();
        self.which_key_enabled = obj
            .and_then(|m| m.get("which_key"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);

        if !self.which_key_enabled {
            self.clear_which_key_state(ctx);
        }
        if self.palette_open {
            self.refresh_palette(ctx);
        }
    }

    fn handle_intent(
        &mut self,
        intent: &EditIntent,
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        if !self.has_palette_focus(ctx) {
            return PluginDispatch::Pass;
        }

        match intent {
            EditIntent::KeyChord(chord) => {
                match chord.key {
                    KeyCode::Escape => self.close_palette(ctx),
                    KeyCode::Char('k' | 'K')
                        if (chord.modifiers.ctrl || chord.modifiers.meta)
                            && !chord.modifiers.alt =>
                    {
                        self.close_palette(ctx);
                    }
                    KeyCode::Enter => self.confirm_palette(ctx),
                    KeyCode::Down => self.move_palette_selection(1, true, ctx),
                    KeyCode::Up => self.move_palette_selection(-1, true, ctx),
                    KeyCode::Char('n' | 'j') if chord.modifiers.ctrl => {
                        self.move_palette_selection(1, true, ctx);
                    }
                    KeyCode::Char('p') if chord.modifiers.ctrl => {
                        self.move_palette_selection(-1, true, ctx);
                    }
                    KeyCode::Backspace => {
                        if chord.modifiers.ctrl {
                            self.query.clear();
                            self.selected_index = 0;
                            self.refresh_palette(ctx);
                        } else if self.query.pop().is_some() {
                            self.selected_index = 0;
                            self.refresh_palette(ctx);
                        }
                    }
                    KeyCode::Char(c)
                        if !chord.modifiers.ctrl
                            && !chord.modifiers.alt
                            && !chord.modifiers.meta =>
                    {
                        self.query.push(c);
                        self.selected_index = 0;
                        self.refresh_palette(ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Text(text_intent) => {
                match text_intent {
                    TextIntent::Insert { text } | TextIntent::CompositionCommit { text, .. } => {
                        self.query.push_str(text);
                        self.selected_index = 0;
                        self.refresh_palette(ctx);
                    }
                    TextIntent::Delete {
                        direction: DeleteDirection::Backward,
                        ..
                    } if self.query.pop().is_some() => {
                        self.selected_index = 0;
                        self.refresh_palette(ctx);
                    }
                    _ => {}
                }
                PluginDispatch::Handled
            }
            EditIntent::Command { .. } => PluginDispatch::Pass,
        }
    }

    fn handle_command(
        &mut self,
        name: &str,
        args: &[String],
        ctx: &mut PluginContext<'_>,
    ) -> PluginDispatch {
        match name {
            "palette.open" => {
                self.open_palette(ctx);
                PluginDispatch::Handled
            }
            "palette.close" => {
                if self.palette_open {
                    self.close_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "palette.toggle" => {
                if self.palette_open {
                    self.close_palette(ctx);
                } else {
                    self.open_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "palette.select_index" => {
                if self.palette_open
                    && !self.visible_commands.is_empty()
                    && let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok())
                {
                    self.selected_index = idx.min(self.visible_commands.len().saturating_sub(1));
                    self.refresh_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "palette.scroll" => {
                if self.palette_open
                    && !self.visible_commands.is_empty()
                    && let Some(delta) = args.first().and_then(|s| s.parse::<isize>().ok())
                {
                    self.selected_index =
                        clamp_index_delta(self.selected_index, self.visible_commands.len(), delta);
                    self.refresh_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "palette.confirm" => {
                if self.palette_open {
                    self.confirm_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "palette.set_query" => {
                if self.palette_open {
                    self.query = args.first().cloned().unwrap_or_default();
                    self.selected_index = 0;
                    self.refresh_palette(ctx);
                }
                PluginDispatch::Handled
            }
            "which_key.select_index" => {
                if ctx
                    .active_overlay()
                    .is_some_and(|o| o.id == WHICH_KEY_OVERLAY_ID)
                    && !self.which_key_items.is_empty()
                    && let Some(idx) = args.first().and_then(|s| s.parse::<usize>().ok())
                {
                    self.which_key_selected =
                        idx.min(self.which_key_items.len().saturating_sub(1));
                    self.refresh_which_key(ctx);
                }
                PluginDispatch::Handled
            }
            "which_key.scroll" => {
                if ctx
                    .active_overlay()
                    .is_some_and(|o| o.id == WHICH_KEY_OVERLAY_ID)
                    && !self.which_key_items.is_empty()
                    && let Some(delta) = args.first().and_then(|s| s.parse::<isize>().ok())
                {
                    self.which_key_selected = clamp_index_delta(
                        self.which_key_selected,
                        self.which_key_items.len(),
                        delta,
                    );
                    self.refresh_which_key(ctx);
                }
                PluginDispatch::Handled
            }
            "which_key.activate" => {
                if ctx
                    .active_overlay()
                    .is_some_and(|o| o.id == WHICH_KEY_OVERLAY_ID)
                    && let Some(next_chord) = self.which_key_chords.get(self.which_key_selected)
                {
                    ctx.queue_replay_intents([EditIntent::KeyChord(next_chord.clone())]);
                }
                PluginDispatch::Handled
            }
            "which_key.close" => {
                self.clear_which_key_state(ctx);
                ctx.clear_pending_keys();
                PluginDispatch::Handled
            }
            _ => PluginDispatch::Pass,
        }
    }

    fn on_pending_keys(&mut self, prefix: &[KeyChord], ctx: &mut PluginContext<'_>) {
        if prefix.is_empty() {
            self.clear_which_key_state(ctx);
            return;
        }
        if !self.which_key_enabled {
            return;
        }
        if let Some(active) = ctx.active_overlay()
            && active.id != WHICH_KEY_OVERLAY_ID
        {
            return;
        }

        let (leader_chords, localleader_chords) = self.leader_chords();
        let is_leader = (!leader_chords.is_empty() && prefix.starts_with(&leader_chords))
            || (!localleader_chords.is_empty() && prefix.starts_with(&localleader_chords));
        if !is_leader {
            self.clear_which_key_state(ctx);
            return;
        }

        let active_mode = ctx.active_mode();
        let commands = ctx.registered_commands();

        // Collect highest-precedence buffer-view keymaps matching `prefix` with >= 1 remaining key.
        let mut winning: Vec<(u8, &KeymapEntry)> = Vec::new();
        for entry in ctx.active_keymaps() {
            if matches!(entry.source, KeymapSource::Overlay(_)) {
                continue;
            }
            let mode_rank = if entry.mode == active_mode {
                1_u8
            } else if entry.mode == "*" {
                0_u8
            } else {
                continue;
            };
            if entry.sequence.len() <= prefix.len() || !entry.sequence.starts_with(prefix) {
                continue;
            }
            let tier = match entry.source {
                KeymapSource::User => 2_u8,
                KeymapSource::Plugin { .. } => 1_u8,
                KeymapSource::Overlay(_) => 0_u8,
            };
            let rank = (tier << 1) | mode_rank;

            if let Some(pos) = winning.iter().position(|(_, e)| e.sequence == entry.sequence) {
                if let Some((best_rank, best_entry)) = winning.get_mut(pos)
                    && (rank > *best_rank
                        || (rank == *best_rank && matches!(entry.source, KeymapSource::User)))
                {
                    *best_rank = rank;
                    *best_entry = entry;
                }
            } else {
                winning.push((rank, entry));
            }
        }

        // Group by immediate next chord.
        let mut groups: Vec<(KeyChord, String, Vec<&KeymapEntry>)> = Vec::new();
        for (_, entry) in winning {
            let Some(next_chord) = entry.sequence.get(prefix.len()) else {
                continue;
            };
            if let Some(pos) = groups.iter().position(|(c, _, _)| c == next_chord) {
                if let Some((_, _, list)) = groups.get_mut(pos) {
                    list.push(entry);
                }
            } else {
                groups.push((next_chord.clone(), format_key_chord(next_chord), vec![entry]));
            }
        }

        if groups.is_empty() {
            self.clear_which_key_state(ctx);
            return;
        }

        groups.sort_by(|a, b| a.1.cmp(&b.1));

        let mut items = Vec::with_capacity(groups.len());
        let mut chords = Vec::with_capacity(groups.len());
        for (next_chord, next_key, entries) in groups {
            let is_single_leaf = entries.len() == 1
                && entries
                    .first()
                    .is_some_and(|e| e.sequence.len() == prefix.len().saturating_add(1));

            let (label, detail) = if is_single_leaf
                && let Some(entry) = entries.first()
            {
                let title = find_command_title(&entry.command, commands)
                    .unwrap_or_else(|| entry.command.clone());
                (
                    format!("{next_key}  ->  {title}"),
                    Some(format_key_sequence(&entry.sequence)),
                )
            } else {
                let group_name = infer_group_name(&entries, commands);
                let mut previews: Vec<String> = Vec::new();
                for entry in &entries {
                    if let Some(sub_chord) = entry.sequence.get(prefix.len().saturating_add(1)) {
                        let formatted = format_key_chord(sub_chord);
                        if !previews.contains(&formatted) {
                            previews.push(formatted);
                        }
                    }
                }
                previews.sort();
                let preview_text = if previews.len() > 4 {
                    let head: Vec<String> = previews.into_iter().take(4).collect();
                    format!("{}, ...", head.join(", "))
                } else {
                    previews.join(", ")
                };
                (
                    format!("{next_key}  ->  +{group_name} ({})", entries.len()),
                    (!preview_text.is_empty()).then_some(preview_text),
                )
            };

            items.push(OverlayItem {
                id: format!("which_key:{next_key}"),
                label,
                detail,
            });
            chords.push(next_chord);
        }

        self.which_key_prefix = prefix.to_vec();
        self.which_key_items = items;
        self.which_key_chords = chords;
        self.which_key_selected = 0;
        self.refresh_which_key(ctx);
    }
}

fn find_command_title(cmd_id: &str, commands: &[CommandDescriptor]) -> Option<String> {
    commands
        .iter()
        .find(|c| c.id == cmd_id)
        .map(|c| c.title.clone())
}

fn infer_group_name(entries: &[&KeymapEntry], commands: &[CommandDescriptor]) -> String {
    let mut shared_category: Option<String> = None;
    for entry in entries {
        let Some(cat) = commands
            .iter()
            .find(|c| c.id == entry.command)
            .map(|c| c.category.as_str())
        else {
            return "group".to_owned();
        };
        match &shared_category {
            None => shared_category = Some(cat.to_owned()),
            Some(existing) if existing == cat => {}
            Some(_) => return "group".to_owned(),
        }
    }
    shared_category.unwrap_or_else(|| "group".to_owned())
}

fn best_binding_label_for_command(
    cmd_id: &str,
    active_mode: &str,
    keymaps: &[KeymapEntry],
) -> Option<String> {
    let mut best: Option<(u8, &KeymapEntry)> = None;
    for entry in keymaps {
        if entry.command != cmd_id || !entry.args.is_empty() {
            continue;
        }
        if matches!(entry.source, KeymapSource::Overlay(_)) {
            continue;
        }
        let mode_score = if entry.mode == active_mode {
            3_u8
        } else if entry.mode == "*" {
            2_u8
        } else if entry.mode == "normal" {
            1_u8
        } else {
            continue;
        };
        let source_score = match entry.source {
            KeymapSource::User => 1_u8,
            KeymapSource::Plugin { .. } => 0_u8,
            KeymapSource::Overlay(_) => 0_u8,
        };
        let score = (mode_score << 1) | source_score;
        let replace = match best {
            None => true,
            Some((best_score, _)) => {
                score > best_score || (score == best_score && matches!(entry.source, KeymapSource::User))
            }
        };
        if replace {
            best = Some((score, entry));
        }
    }
    best.map(|(_, entry)| format_key_sequence(&entry.sequence))
}
