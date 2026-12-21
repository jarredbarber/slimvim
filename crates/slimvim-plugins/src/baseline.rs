use crate::context::ViewAction;
use crate::host::{CommittedWalTx, HostBootstrap, HostError, wal_kind_for_tx};
use crate::plugin::{TextIntentOutcome, build_text_intent_outcome};
use slimvim_core::wal::WalTxKind;
use slimvim_core::{
    BufferId, DeleteDirection, EditIntent, EditOrigin, KeyCode, Selection, SelectionSet,
    TextIntent, Transaction, ViewId, clamp_byte_to_char_boundary,
};

/// Result of applying a baseline edit, text intent, cursor motion, or undo/redo
/// through `HostBootstrap`.
#[derive(Debug, Clone)]
pub struct BaselineOutcome {
    pub buffer_id: BufferId,
    pub wal_tx: CommittedWalTx,
    pub scroll_to_cursor: bool,
}

enum BaselineMove {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

impl HostBootstrap {
    /// Apply a baseline fallback `EditIntent` through `HostBootstrap` hooks when plugins
    /// returned `PluginDispatch::Pass`.
    pub fn apply_baseline_intent(
        &mut self,
        intent: &EditIntent,
        now_ms: u64,
    ) -> Result<Option<BaselineOutcome>, HostError> {
        let Some(view_id) = self.workspace().active_view_id() else {
            return Ok(None);
        };
        let Some(view) = self.workspace().view(view_id) else {
            return Ok(None);
        };
        let buffer_id = view.buffer_id;

        match intent {
            EditIntent::Text(text_intent) => {
                self.apply_baseline_text(buffer_id, view_id, text_intent, now_ms)
            }
            EditIntent::KeyChord(chord) => {
                let no_mods = !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.meta;
                match chord.key {
                    KeyCode::Char('z' | 'Z')
                        if (chord.modifiers.ctrl || chord.modifiers.meta)
                            && !chord.modifiers.alt =>
                    {
                        if chord.modifiers.shift {
                            self.apply_baseline_redo(buffer_id, view_id, now_ms)
                        } else {
                            self.apply_baseline_undo(buffer_id, view_id, now_ms)
                        }
                    }
                    KeyCode::Char('y')
                        if chord.modifiers.ctrl
                            && !chord.modifiers.alt
                            && !chord.modifiers.meta =>
                    {
                        self.apply_baseline_redo(buffer_id, view_id, now_ms)
                    }
                    KeyCode::PageUp if no_mods => {
                        self.move_cursor_baseline(buffer_id, view_id, BaselineMove::PageUp, now_ms)
                    }
                    KeyCode::PageDown if no_mods => self.move_cursor_baseline(
                        buffer_id,
                        view_id,
                        BaselineMove::PageDown,
                        now_ms,
                    ),
                    _ if self.is_plugin_enabled("mode_vim") != Some(true) => match chord.key {
                        KeyCode::Char(ch) if no_mods => {
                            let mut utf8 = [0u8; 4];
                            let text = ch.encode_utf8(&mut utf8).to_owned();
                            self.apply_baseline_text(
                                buffer_id,
                                view_id,
                                &TextIntent::Insert { text },
                                now_ms,
                            )
                        }
                        KeyCode::Enter if no_mods => self.apply_baseline_text(
                            buffer_id,
                            view_id,
                            &TextIntent::Insert {
                                text: "\n".to_owned(),
                            },
                            now_ms,
                        ),
                        KeyCode::Tab if no_mods => self.apply_baseline_text(
                            buffer_id,
                            view_id,
                            &TextIntent::Insert {
                                text: "\t".to_owned(),
                            },
                            now_ms,
                        ),
                        KeyCode::Backspace if no_mods => self.apply_baseline_text(
                            buffer_id,
                            view_id,
                            &TextIntent::Delete {
                                range: None,
                                direction: DeleteDirection::Backward,
                            },
                            now_ms,
                        ),
                        KeyCode::Delete if no_mods => self.apply_baseline_text(
                            buffer_id,
                            view_id,
                            &TextIntent::Delete {
                                range: None,
                                direction: DeleteDirection::Forward,
                            },
                            now_ms,
                        ),
                        KeyCode::Left if no_mods => {
                            self.move_cursor_baseline(buffer_id, view_id, BaselineMove::Left, now_ms)
                        }
                        KeyCode::Right if no_mods => self.move_cursor_baseline(
                            buffer_id,
                            view_id,
                            BaselineMove::Right,
                            now_ms,
                        ),
                        KeyCode::Up if no_mods => {
                            self.move_cursor_baseline(buffer_id, view_id, BaselineMove::Up, now_ms)
                        }
                        KeyCode::Down if no_mods => {
                            self.move_cursor_baseline(buffer_id, view_id, BaselineMove::Down, now_ms)
                        }
                        KeyCode::Home if no_mods => {
                            self.move_cursor_baseline(buffer_id, view_id, BaselineMove::Home, now_ms)
                        }
                        KeyCode::End if no_mods => {
                            self.move_cursor_baseline(buffer_id, view_id, BaselineMove::End, now_ms)
                        }
                        _ => Ok(None),
                    },
                    _ => Ok(None),
                }
            }
            EditIntent::Command { .. } => Ok(None),
        }
    }

    fn apply_baseline_text(
        &mut self,
        buffer_id: BufferId,
        view_id: ViewId,
        text_intent: &TextIntent,
        now_ms: u64,
    ) -> Result<Option<BaselineOutcome>, HostError> {
        let outcome = {
            let Some(buf) = self.workspace().buffer(buffer_id) else {
                return Ok(None);
            };
            let Some(view) = self.workspace().view(view_id) else {
                return Ok(None);
            };
            build_text_intent_outcome(
                buffer_id,
                view_id,
                buf.rope(),
                view.selections(),
                EditOrigin::User,
                text_intent,
            )
        };

        match outcome {
            TextIntentOutcome::Noop => Ok(None),
            TextIntentOutcome::ViewAction(ViewAction::Undo(target)) => {
                self.apply_baseline_undo(buffer_id, target.unwrap_or(view_id), now_ms)
            }
            TextIntentOutcome::ViewAction(ViewAction::Redo(target)) => {
                self.apply_baseline_redo(buffer_id, target.unwrap_or(view_id), now_ms)
            }
            TextIntentOutcome::ViewAction(_) => Ok(None),
            TextIntentOutcome::Transaction(tx) => {
                let kind = wal_kind_for_tx(&tx);
                let receipt = self.apply_transaction(tx, now_ms)?;
                Ok(Some(BaselineOutcome {
                    buffer_id,
                    wal_tx: CommittedWalTx {
                        buffer_id,
                        from_rev: receipt.from_rev,
                        to_rev: receipt.to_rev,
                        kind,
                    },
                    scroll_to_cursor: !matches!(text_intent, TextIntent::SetSelections { .. }),
                }))
            }
        }
    }

    fn apply_baseline_undo(
        &mut self,
        buffer_id: BufferId,
        view_id: ViewId,
        now_ms: u64,
    ) -> Result<Option<BaselineOutcome>, HostError> {
        let Some(receipt) = self.undo(view_id, now_ms)? else {
            return Ok(None);
        };
        Ok(Some(BaselineOutcome {
            buffer_id,
            wal_tx: CommittedWalTx {
                buffer_id,
                from_rev: receipt.from_rev,
                to_rev: receipt.to_rev,
                kind: WalTxKind::Undo,
            },
            scroll_to_cursor: true,
        }))
    }

    fn apply_baseline_redo(
        &mut self,
        buffer_id: BufferId,
        view_id: ViewId,
        now_ms: u64,
    ) -> Result<Option<BaselineOutcome>, HostError> {
        let Some(receipt) = self.redo(view_id, now_ms)? else {
            return Ok(None);
        };
        Ok(Some(BaselineOutcome {
            buffer_id,
            wal_tx: CommittedWalTx {
                buffer_id,
                from_rev: receipt.from_rev,
                to_rev: receipt.to_rev,
                kind: WalTxKind::Redo,
            },
            scroll_to_cursor: true,
        }))
    }

    fn move_cursor_baseline(
        &mut self,
        buffer_id: BufferId,
        view_id: ViewId,
        movement: BaselineMove,
        now_ms: u64,
    ) -> Result<Option<BaselineOutcome>, HostError> {
        let (next_sel, next_viewport) = {
            let Some(buf) = self.workspace().buffer(buffer_id) else {
                return Ok(None);
            };
            let Some(view) = self.workspace().view(view_id) else {
                return Ok(None);
            };
            let rope = buf.rope();
            let primary = view.selections().primary();
            let head = clamp_byte_to_char_boundary(rope, primary.head);
            let ch_idx = rope.byte_to_char(head);
            let line_idx = rope.char_to_line(ch_idx);
            let line_start_char = rope.line_to_char(line_idx);
            let col_chars = ch_idx.saturating_sub(line_start_char);
            let desired_col = primary.goal_column.unwrap_or(col_chars);
            let total_lines = rope.len_lines().max(1);
            let last_line = total_lines.saturating_sub(1);
            let page = view.viewport.height_rows.max(1);

            let mut vp = view.viewport;
            let (next_byte, next_goal) = match movement {
                BaselineMove::Left => {
                    let byte = if ch_idx == 0 {
                        head
                    } else {
                        rope.char_to_byte(ch_idx - 1)
                    };
                    (byte, None)
                }
                BaselineMove::Right => {
                    let byte = if ch_idx >= rope.len_chars() {
                        head
                    } else {
                        rope.char_to_byte(ch_idx + 1)
                    };
                    (byte, None)
                }
                BaselineMove::Home => (rope.char_to_byte(line_start_char), None),
                BaselineMove::End => {
                    let len = buf.line_content_char_len(line_idx).unwrap_or(0);
                    (rope.char_to_byte(line_start_char.saturating_add(len)), None)
                }
                BaselineMove::Up => {
                    let byte = if line_idx == 0 {
                        head
                    } else {
                        byte_on_line_at_col(buf, line_idx - 1, desired_col)
                    };
                    (byte, Some(desired_col))
                }
                BaselineMove::Down => {
                    let byte = if line_idx >= last_line {
                        head
                    } else {
                        byte_on_line_at_col(buf, line_idx + 1, desired_col)
                    };
                    (byte, Some(desired_col))
                }
                BaselineMove::PageUp => {
                    let target_line = line_idx.saturating_sub(page);
                    vp.scroll_line = vp.scroll_line.saturating_sub(page);
                    let byte = if target_line == line_idx {
                        head
                    } else {
                        byte_on_line_at_col(buf, target_line, desired_col)
                    };
                    (byte, Some(desired_col))
                }
                BaselineMove::PageDown => {
                    let target_line = line_idx.saturating_add(page).min(last_line);
                    let max_scroll = total_lines.saturating_sub(page);
                    vp.scroll_line = vp.scroll_line.saturating_add(page).min(max_scroll);
                    let byte = if target_line == line_idx {
                        head
                    } else {
                        byte_on_line_at_col(buf, target_line, desired_col)
                    };
                    (byte, Some(desired_col))
                }
            };

            if next_byte == head && vp == view.viewport {
                return Ok(None);
            }

            let next_sel = Selection {
                anchor: next_byte,
                head: next_byte,
                goal_column: next_goal,
            };
            (next_sel, (vp != view.viewport).then_some(vp))
        };

        let mut builder = Transaction::builder(buffer_id)
            .target_view(view_id)
            .record_undo(false)
            .set_selections(SelectionSet::single(next_sel));
        if let Some(vp) = next_viewport {
            builder = builder.viewport(vp);
        }
        let tx = builder.build();
        let kind = wal_kind_for_tx(&tx);
        let receipt = self.apply_transaction(tx, now_ms)?;
        Ok(Some(BaselineOutcome {
            buffer_id,
            wal_tx: CommittedWalTx {
                buffer_id,
                from_rev: receipt.from_rev,
                to_rev: receipt.to_rev,
                kind,
            },
            scroll_to_cursor: true,
        }))
    }
}

fn byte_on_line_at_col(buf: &slimvim_core::Buffer, line_idx: usize, desired_col: usize) -> usize {
    let rope = buf.rope();
    let target_col = desired_col.min(buf.line_content_char_len(line_idx).unwrap_or(0));
    rope.char_to_byte(rope.line_to_char(line_idx).saturating_add(target_col))
}
