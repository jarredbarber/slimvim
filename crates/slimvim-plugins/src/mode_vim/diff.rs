use crate::conflict::{DiffLineKind, compute_line_diff, split_lines_lossless};
use crate::context::{PluginContext, ViewAction};
use crate::mode_vim::ex::resolve_path_to_uri;
use crate::mode_vim::motion::{ensure_cursor_visible, first_non_blank_byte};
use crate::plugin::infer_language_id;
use ropey::Rope;
use slimvim_core::{
    Buffer, BufferId, Decoration, DecorationId, DecorationKind, DecorationOp, EditOrigin,
    MappingBias, Selection, SelectionSet, SplitDirection, Transaction, ViewId, ViewState,
    VirtualLine,
};
use slimvim_protocol::{RequestId, SystemRequest, SystemResponse, Uri};
use std::collections::HashSet;

pub const DIFF_DECORATION_NAMESPACE: &str = "mode_vim.diff";
const DIFF_DECORATION_ID_BASE: u64 = 0x5649_4D00_0000_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub a_start: usize,
    pub a_count: usize,
    pub b_start: usize,
    pub b_count: usize,
}

#[derive(Debug, Clone)]
struct PendingDiffSplitRead {
    request_id: RequestId,
    orig_view_id: ViewId,
    direction: SplitDirection,
}

struct ResolvedDiffPair<'a> {
    active_vid: ViewId,
    active_view: &'a ViewState,
    active_buf: &'a Buffer,
    partner_vid: ViewId,
    partner_buf: &'a Buffer,
}

#[derive(Debug, Default)]
pub struct DiffState {
    diff_views: Vec<ViewId>,
    decorated_buffers: HashSet<BufferId>,
    pending_split_for_new_view: bool,
    pending_read: Option<PendingDiffSplitRead>,
    next_dec_seq: u64,
}

impl DiffState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn diff_this(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let Some(view) = ctx.active_view() else {
            return;
        };
        let vid = view.id;
        if !self.diff_views.contains(&vid) {
            self.diff_views.push(vid);
        }
        self.refresh_diff(origin, ctx);
        ctx.set_status_message(Some("Diff mode enabled".to_owned()));
    }

    pub fn diff_off(&mut self, all: bool, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        if all {
            let views = std::mem::take(&mut self.diff_views);
            self.clear_all_diff_state(&views, origin, ctx);
            ctx.set_status_message(Some("Diff mode disabled for all views".to_owned()));
            return;
        }
        let Some(vid) = ctx.active_view().map(|v| v.id) else {
            return;
        };
        self.diff_views.retain(|&id| id != vid);
        self.clear_view_diff(vid, origin.clone(), ctx);
        self.refresh_diff(origin, ctx);
        ctx.set_status_message(Some("Diff mode disabled".to_owned()));
    }

    pub fn diff_split(
        &mut self,
        path: Option<&str>,
        direction: SplitDirection,
        workspace_root: Option<&Uri>,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(orig_view) = ctx.active_view() else {
            return;
        };
        let orig_view_id = orig_view.id;
        if !self.diff_views.contains(&orig_view_id) {
            self.diff_views.push(orig_view_id);
        }

        let Some(raw_path) = path.map(str::trim).filter(|s| !s.is_empty()) else {
            self.pending_split_for_new_view = true;
            ctx.queue_view_action(ViewAction::Split {
                target_view: Some(orig_view_id),
                direction,
                buffer_id: None,
            });
            return;
        };

        let active_uri = ctx.active_buffer().map(Buffer::uri);
        let uri = match resolve_path_to_uri(raw_path, active_uri, workspace_root) {
            Ok(uri) => uri,
            Err(err) => {
                ctx.set_status_message(Some(format!("Invalid path '{raw_path}': {err}")));
                return;
            }
        };

        if let Some(existing_buf_id) = ctx.workspace().buffer_id_for_uri(&uri) {
            self.pending_split_for_new_view = true;
            ctx.queue_view_action(ViewAction::Split {
                target_view: Some(orig_view_id),
                direction,
                buffer_id: Some(existing_buf_id),
            });
            self.refresh_diff(origin, ctx);
            return;
        }

        let request_id = ctx.send_system_request(SystemRequest::Read { uri });
        self.pending_read = Some(PendingDiffSplitRead {
            request_id,
            orig_view_id,
            direction,
        });
    }

    pub fn on_buffer_or_focus_event(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        let had_closed_view = self
            .diff_views
            .iter()
            .any(|&vid| ctx.workspace().view(vid).is_none());
        if self.pending_split_for_new_view {
            let Some(active_vid) = ctx.active_view().map(|v| v.id) else {
                if had_closed_view {
                    self.refresh_diff(origin, ctx);
                }
                return;
            };
            self.pending_split_for_new_view = false;
            if !self.diff_views.contains(&active_vid) {
                self.diff_views.push(active_vid);
            }
            self.refresh_diff(origin, ctx);
            return;
        }
        if had_closed_view {
            self.refresh_diff(origin, ctx);
        }
    }

    pub fn on_tab_only(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        if self.diff_views.is_empty() {
            return;
        }
        let Some(active_tab) = ctx.workspace().active_tab() else {
            return;
        };
        let mut active_leaves = Vec::new();
        if let Some(root) = &active_tab.root_split {
            root.collect_leaves(&mut active_leaves);
        } else if let Some(vid) = active_tab.active_view {
            active_leaves.push(vid);
        }
        let prev_len = self.diff_views.len();
        self.diff_views.retain(|vid| active_leaves.contains(vid));
        if self.diff_views.len() != prev_len {
            self.refresh_diff(origin, ctx);
        }
    }

    pub fn on_buffer_close(&mut self, buffer_id: BufferId) {
        self.decorated_buffers.remove(&buffer_id);
    }

    pub fn on_system_response(
        &mut self,
        id: Option<&RequestId>,
        response: &SystemResponse,
        ctx: &mut PluginContext<'_>,
    ) -> bool {
        match response {
            SystemResponse::Read {
                uri,
                content,
                base_revision,
                ..
            } => {
                let Some(pending) = &self.pending_read else {
                    return false;
                };
                if id != Some(&pending.request_id) {
                    return false;
                }
                let Some(pending) = self.pending_read.take() else {
                    return false;
                };
                if ctx.workspace().view(pending.orig_view_id).is_none() {
                    self.diff_views
                        .retain(|&vid| ctx.workspace().view(vid).is_some());
                    ctx.set_status_message(Some(
                        "Diff split aborted: original view closed".to_owned(),
                    ));
                    return true;
                }
                let language_id = infer_language_id(uri.path()).map(str::to_owned);
                self.pending_split_for_new_view = true;
                ctx.queue_view_action(ViewAction::Split {
                    target_view: Some(pending.orig_view_id),
                    direction: pending.direction,
                    buffer_id: None,
                });
                ctx.queue_view_action(ViewAction::Open {
                    uri: uri.clone(),
                    text: content.clone(),
                    base_revision: Some(base_revision.clone()),
                    language_id,
                });
                true
            }
            SystemResponse::Error(err) => {
                if let Some(req_id) = id
                    && self
                        .pending_read
                        .as_ref()
                        .is_some_and(|p| &p.request_id == req_id)
                {
                    self.pending_read = None;
                    ctx.set_status_message(Some(format!("Diff split failed: {}", err.message)));
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn on_transaction_text_changed(
        &mut self,
        buffer_id: BufferId,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        let touches_diff = self.diff_views.iter().any(|&vid| {
            ctx.workspace()
                .view(vid)
                .is_some_and(|v| v.buffer_id == buffer_id)
        });
        if touches_diff {
            self.refresh_diff(origin, ctx);
        }
    }

    pub fn refresh_diff(&mut self, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        // Prune closed views first.
        self.diff_views
            .retain(|&vid| ctx.workspace().view(vid).is_some());

        // Clear previous diff decorations on all tracked buffers.
        let prev_bufs: Vec<BufferId> = self.decorated_buffers.drain().collect();
        for buf_id in prev_bufs {
            if ctx.workspace().buffer(buf_id).is_some() {
                let tx = Transaction::builder(buf_id)
                    .origin(origin.clone())
                    .record_undo(false)
                    .decoration_op(DecorationOp::ClearNamespace(
                        DIFF_DECORATION_NAMESPACE.to_owned(),
                    ))
                    .build();
                ctx.queue_transaction(tx);
            }
        }

        if self.diff_views.len() < 2 {
            for &vid in &self.diff_views {
                ctx.queue_view_action(ViewAction::SetVirtualLines {
                    target_view: Some(vid),
                    lines: Vec::new(),
                });
            }
            return;
        }

        // Pair the first two diff views (or active view with its partner).
        let Some(&view_a) = self.diff_views.first() else {
            return;
        };
        let Some(&view_b) = self.diff_views.get(1) else {
            return;
        };

        let Some((buf_a_id, text_a, rope_a, lines_a)) = snapshot_view_buffer(view_a, ctx) else {
            return;
        };
        let Some((buf_b_id, text_b, rope_b, lines_b)) = snapshot_view_buffer(view_b, ctx) else {
            return;
        };

        let hunks = extract_hunks(&text_a, &text_b);

        let (decs_a, vlines_a) = self.build_side_overlays(&rope_a, lines_a, &hunks, true);
        let (decs_b, vlines_b) = self.build_side_overlays(&rope_b, lines_b, &hunks, false);

        if buf_a_id != buf_b_id {
            self.queue_decorations(buf_a_id, decs_a, origin.clone(), ctx);
            self.queue_decorations(buf_b_id, decs_b, origin, ctx);
        } else {
            self.queue_decorations(buf_a_id, decs_a, origin, ctx);
        }

        ctx.queue_view_action(ViewAction::SetVirtualLines {
            target_view: Some(view_a),
            lines: vlines_a,
        });
        ctx.queue_view_action(ViewAction::SetVirtualLines {
            target_view: Some(view_b),
            lines: vlines_b,
        });
    }

    fn resolve_pair<'a>(
        &self,
        missing_pair_msg: &str,
        ctx: &'a mut PluginContext<'_>,
    ) -> Option<ResolvedDiffPair<'a>> {
        let Some((active_vid, partner_vid)) = self.active_pair(ctx) else {
            ctx.set_status_message(Some(missing_pair_msg.to_owned()));
            return None;
        };
        let active_view = ctx.workspace().view(active_vid)?;
        let active_buf = ctx.workspace().buffer(active_view.buffer_id)?;
        let partner_view = ctx.workspace().view(partner_vid)?;
        let partner_buf = ctx.workspace().buffer(partner_view.buffer_id)?;
        Some(ResolvedDiffPair {
            active_vid,
            active_view,
            active_buf,
            partner_vid,
            partner_buf,
        })
    }

    pub fn jump_hunk(
        &self,
        forward: bool,
        count: usize,
        scrolloff: usize,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(pair) = self.resolve_pair("Not in diff mode with 2 views", ctx) else {
            return;
        };
        let active_vid = pair.active_vid;
        let active_view = pair.active_view;
        let active_buf = pair.active_buf;
        let partner_buf = pair.partner_buf;

        let hunks = extract_hunks(&active_buf.text(), &partner_buf.text());
        if hunks.is_empty() {
            ctx.set_status_message(Some("No diff hunks".to_owned()));
            return;
        }

        let rope = active_buf.rope();
        let total_lines = rope.len_lines().max(1);
        let cur_line = rope.byte_to_line(active_view.selections().primary().head.min(rope.len_bytes()));
        let n = count.max(1);

        let target_line = if forward {
            hunks
                .iter()
                .filter(|h| h.a_start > cur_line)
                .nth(n.saturating_sub(1))
                .map(|h| h.a_start)
        } else {
            hunks
                .iter()
                .rev()
                .filter(|h| h.a_start < cur_line)
                .nth(n.saturating_sub(1))
                .map(|h| h.a_start)
        };

        let Some(dest_line) = target_line else {
            ctx.set_status_message(Some(if forward {
                "No next diff hunk".to_owned()
            } else {
                "No previous diff hunk".to_owned()
            }));
            return;
        };
        let clamped_line = dest_line.min(total_lines.saturating_sub(1));
        let target_byte = first_non_blank_byte(rope, clamped_line, false);
        let vp = ensure_cursor_visible(rope, active_view.viewport, target_byte, scrolloff);
        let mut builder = Transaction::builder(active_buf.id())
            .target_view(active_vid)
            .origin(origin)
            .record_undo(false)
            .set_selections(SelectionSet::single(Selection::cursor(target_byte)));
        if let Some(vp) = vp {
            builder = builder.viewport(vp);
        }
        ctx.queue_transaction(builder.build());
    }

    pub fn apply_hunk(
        &self,
        get_from_other: bool,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        let Some(pair) = self.resolve_pair("E99: Current buffer is not in diff mode", ctx) else {
            return;
        };
        let active_vid = pair.active_vid;
        let active_view = pair.active_view;
        let active_buf = pair.active_buf;
        let partner_vid = pair.partner_vid;
        let partner_buf = pair.partner_buf;

        let active_text = active_buf.text();
        let partner_text = partner_buf.text();
        let hunks = extract_hunks(&active_text, &partner_text);

        let cur_line = active_buf
            .rope()
            .byte_to_line(active_view.selections().primary().head.min(active_buf.len_bytes()));
        let Some(hunk) = find_hunk_at_line(&hunks, cur_line) else {
            ctx.set_status_message(Some("No diff hunk at cursor".to_owned()));
            return;
        };

        let active_lines = split_lines_lossless(&active_text);
        let partner_lines = split_lines_lossless(&partner_text);

        if get_from_other {
            let replacement = slice_lines(&partner_lines, hunk.b_start, hunk.b_count);
            let (start_byte, end_byte, inserted) = compute_line_range_replacement(
                active_buf.rope(),
                active_lines.len(),
                hunk.a_start,
                hunk.a_count,
                replacement,
            );
            let tx = Transaction::builder(active_buf.id())
                .target_view(active_vid)
                .origin(origin)
                .replace(start_byte, end_byte, inserted)
                .set_selections(SelectionSet::single(Selection::cursor(start_byte)))
                .build();
            ctx.queue_transaction(tx);
        } else {
            let replacement = slice_lines(&active_lines, hunk.a_start, hunk.a_count);
            let (start_byte, end_byte, inserted) = compute_line_range_replacement(
                partner_buf.rope(),
                partner_lines.len(),
                hunk.b_start,
                hunk.b_count,
                replacement,
            );
            let tx = Transaction::builder(partner_buf.id())
                .target_view(partner_vid)
                .origin(origin)
                .replace(start_byte, end_byte, inserted)
                .build();
            ctx.queue_transaction(tx);
        }
    }

    fn active_pair(&self, ctx: &PluginContext<'_>) -> Option<(ViewId, ViewId)> {
        let active_vid = ctx.active_view()?.id;
        if !self.diff_views.contains(&active_vid) || self.diff_views.len() < 2 {
            return None;
        }
        let partner = self
            .diff_views
            .iter()
            .copied()
            .find(|&id| id != active_vid && ctx.workspace().view(id).is_some())?;
        Some((active_vid, partner))
    }

    fn clear_view_diff(&self, view_id: ViewId, origin: EditOrigin, ctx: &mut PluginContext<'_>) {
        ctx.queue_view_action(ViewAction::SetVirtualLines {
            target_view: Some(view_id),
            lines: Vec::new(),
        });
        if let Some(view) = ctx.workspace().view(view_id) {
            let buf_id = view.buffer_id;
            let other_uses_buf = self.diff_views.iter().any(|&vid| {
                vid != view_id
                    && ctx
                        .workspace()
                        .view(vid)
                        .is_some_and(|v| v.buffer_id == buf_id)
            });
            if !other_uses_buf && ctx.workspace().buffer(buf_id).is_some() {
                let tx = Transaction::builder(buf_id)
                    .origin(origin)
                    .record_undo(false)
                    .decoration_op(DecorationOp::ClearNamespace(
                        DIFF_DECORATION_NAMESPACE.to_owned(),
                    ))
                    .build();
                ctx.queue_transaction(tx);
            }
        }
    }

    fn clear_all_diff_state(
        &mut self,
        views: &[ViewId],
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        for &vid in views {
            ctx.queue_view_action(ViewAction::SetVirtualLines {
                target_view: Some(vid),
                lines: Vec::new(),
            });
        }
        let bufs: Vec<BufferId> = self.decorated_buffers.drain().collect();
        for buf_id in bufs {
            if ctx.workspace().buffer(buf_id).is_some() {
                let tx = Transaction::builder(buf_id)
                    .origin(origin.clone())
                    .record_undo(false)
                    .decoration_op(DecorationOp::ClearNamespace(
                        DIFF_DECORATION_NAMESPACE.to_owned(),
                    ))
                    .build();
                ctx.queue_transaction(tx);
            }
        }
    }

    fn next_dec_id(&mut self) -> DecorationId {
        self.next_dec_seq = self.next_dec_seq.saturating_add(1);
        DecorationId(DIFF_DECORATION_ID_BASE.saturating_add(self.next_dec_seq))
    }

    fn queue_decorations(
        &mut self,
        buf_id: BufferId,
        decorations: Vec<Decoration>,
        origin: EditOrigin,
        ctx: &mut PluginContext<'_>,
    ) {
        if decorations.is_empty() {
            return;
        }
        self.decorated_buffers.insert(buf_id);
        let mut builder = Transaction::builder(buf_id)
            .origin(origin)
            .record_undo(false)
            .decoration_op(DecorationOp::ClearNamespace(
                DIFF_DECORATION_NAMESPACE.to_owned(),
            ));
        for dec in decorations {
            builder = builder.add_decoration(dec);
        }
        ctx.queue_transaction(builder.build());
    }

    fn build_side_overlays(
        &mut self,
        rope: &Rope,
        content_line_count: usize,
        hunks: &[DiffHunk],
        is_left: bool,
    ) -> (Vec<Decoration>, Vec<VirtualLine>) {
        let mut decs = Vec::new();
        let mut vlines = Vec::new();
        let total_rope_lines = rope.len_lines().max(1);

        for hunk in hunks {
            let (self_start, self_count, other_count) = if is_left {
                (hunk.a_start, hunk.a_count, hunk.b_count)
            } else {
                (hunk.b_start, hunk.b_count, hunk.a_count)
            };

            if self_count > 0 {
                let token = if other_count > 0 {
                    "diff_change"
                } else {
                    "diff_add"
                };
                for offset in 0..self_count {
                    let line_idx = self_start.saturating_add(offset);
                    if line_idx >= total_rope_lines {
                        break;
                    }
                    let start_byte = rope.line_to_byte(line_idx);
                    let next_line_byte = if line_idx.saturating_add(1) < rope.len_lines() {
                        rope.line_to_byte(line_idx.saturating_add(1))
                    } else {
                        rope.len_bytes()
                    };
                    let end_byte = next_line_byte.max(start_byte);
                    decs.push(Decoration {
                        id: self.next_dec_id(),
                        namespace: DIFF_DECORATION_NAMESPACE.to_owned(),
                        kind: DecorationKind::Highlight,
                        start_byte,
                        end_byte,
                        start_bias: MappingBias::Left,
                        end_bias: MappingBias::Right,
                        label: Some(token.to_owned()),
                        style_token: Some(token.to_owned()),
                    });
                }
            } else if other_count > 0 {
                let anchor_line = self_start
                    .min(content_line_count.saturating_sub(1))
                    .min(total_rope_lines.saturating_sub(1));
                let anchor_byte = rope.line_to_byte(anchor_line);
                decs.push(Decoration {
                    id: self.next_dec_id(),
                    namespace: DIFF_DECORATION_NAMESPACE.to_owned(),
                    kind: DecorationKind::Custom("diff_delete".to_owned()),
                    start_byte: anchor_byte,
                    end_byte: anchor_byte,
                    start_bias: MappingBias::Left,
                    end_bias: MappingBias::Left,
                    label: Some("diff_delete".to_owned()),
                    style_token: Some("diff_delete".to_owned()),
                });
            }

            if other_count > self_count {
                let filler_count = other_count.saturating_sub(self_count);
                let after_line = if self_count > 0 {
                    self_start.saturating_add(self_count).saturating_sub(1)
                } else {
                    self_start.saturating_sub(1)
                }
                .min(total_rope_lines.saturating_sub(1));
                for _ in 0..filler_count {
                    vlines.push(VirtualLine {
                        after_logical_line: after_line,
                        text: "--------".to_owned(),
                        style_token: Some("diff_delete".to_owned()),
                    });
                }
            }
        }

        (decs, vlines)
    }
}

fn snapshot_view_buffer(
    view_id: ViewId,
    ctx: &PluginContext<'_>,
) -> Option<(BufferId, String, Rope, usize)> {
    let view = ctx.workspace().view(view_id)?;
    let buf = ctx.workspace().buffer(view.buffer_id)?;
    let text = buf.text();
    let line_count = split_lines_lossless(&text).len();
    Some((buf.id(), text, buf.rope().clone(), line_count))
}

#[must_use]
pub fn extract_hunks(local_text: &str, remote_text: &str) -> Vec<DiffHunk> {
    let summary = compute_line_diff(local_text, remote_text);
    let mut hunks = Vec::new();
    let mut current: Option<DiffHunk> = None;
    let mut cur_a = 0usize;
    let mut cur_b = 0usize;

    for line in &summary.lines {
        match line.kind {
            DiffLineKind::Context => {
                if let Some(hunk) = current.take() {
                    hunks.push(hunk);
                }
                cur_a = line.local_line.unwrap_or(cur_a);
                cur_b = line.remote_line.unwrap_or(cur_b);
            }
            DiffLineKind::LocalOnly => {
                let l_idx = line.local_line.unwrap_or(1).saturating_sub(1);
                match &mut current {
                    Some(h) => {
                        if h.a_count == 0 {
                            h.a_start = l_idx;
                        }
                        h.a_count = h.a_count.saturating_add(1);
                    }
                    None => {
                        current = Some(DiffHunk {
                            a_start: l_idx,
                            a_count: 1,
                            b_start: cur_b,
                            b_count: 0,
                        });
                    }
                }
                cur_a = l_idx.saturating_add(1);
            }
            DiffLineKind::RemoteOnly => {
                let r_idx = line.remote_line.unwrap_or(1).saturating_sub(1);
                match &mut current {
                    Some(h) => {
                        if h.b_count == 0 {
                            h.b_start = r_idx;
                        }
                        h.b_count = h.b_count.saturating_add(1);
                    }
                    None => {
                        current = Some(DiffHunk {
                            a_start: cur_a,
                            a_count: 0,
                            b_start: r_idx,
                            b_count: 1,
                        });
                    }
                }
                cur_b = r_idx.saturating_add(1);
            }
        }
    }
    if let Some(hunk) = current.take() {
        hunks.push(hunk);
    }
    hunks
}

fn find_hunk_at_line(hunks: &[DiffHunk], cur_line: usize) -> Option<&DiffHunk> {
    if let Some(exact) = hunks.iter().find(|h| {
        h.a_count > 0 && cur_line >= h.a_start && cur_line < h.a_start.saturating_add(h.a_count)
    }) {
        return Some(exact);
    }
    hunks.iter().find(|h| {
        h.a_count == 0
            && (cur_line == h.a_start || cur_line.saturating_add(1) == h.a_start)
    })
}

fn slice_lines<'a>(lines: &'a [&'a str], start: usize, count: usize) -> &'a [&'a str] {
    let end = start.saturating_add(count).min(lines.len());
    let clamped_start = start.min(end);
    lines.get(clamped_start..end).unwrap_or(&[])
}

fn compute_line_range_replacement(
    rope: &Rope,
    total_lines: usize,
    start_line: usize,
    count: usize,
    replacement: &[&str],
) -> (usize, usize, String) {
    let len_bytes = rope.len_bytes();
    let ends_with_nl = len_bytes > 0 && rope.byte(len_bytes.saturating_sub(1)) == b'\n';

    if count > 0 {
        let clamped_start = start_line.min(total_lines.saturating_sub(1));
        let start_byte = rope.line_to_byte(clamped_start);
        let end_line = clamped_start.saturating_add(count);

        if replacement.is_empty() {
            if end_line < total_lines {
                let end_byte = rope.line_to_byte(end_line);
                (start_byte, end_byte, String::new())
            } else if clamped_start > 0 && !ends_with_nl {
                let prev_end = rope.line_to_byte(clamped_start).saturating_sub(1);
                (prev_end, len_bytes, String::new())
            } else {
                (start_byte, len_bytes, String::new())
            }
        } else if end_line < total_lines {
            let end_byte = rope.line_to_byte(end_line);
            let inserted = format!("{}\n", replacement.join("\n"));
            (start_byte, end_byte, inserted)
        } else {
            let mut inserted = replacement.join("\n");
            if ends_with_nl {
                inserted.push('\n');
            }
            (start_byte, len_bytes, inserted)
        }
    } else {
        if replacement.is_empty() {
            return (0, 0, String::new());
        }
        if start_line < total_lines {
            let insert_at = rope.line_to_byte(start_line);
            let inserted = format!("{}\n", replacement.join("\n"));
            (insert_at, insert_at, inserted)
        } else {
            let mut inserted = String::new();
            if len_bytes > 0 && !ends_with_nl {
                inserted.push('\n');
            }
            inserted.push_str(&replacement.join("\n"));
            if len_bytes == 0 || ends_with_nl {
                inserted.push('\n');
            }
            (len_bytes, len_bytes, inserted)
        }
    }
}
