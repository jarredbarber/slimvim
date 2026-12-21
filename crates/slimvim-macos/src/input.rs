use slimvim_core::{EditIntent, KeyChord, KeyCode, KeyModifiers, Selection, TextIntent, Workspace};
use slimvim_render::atlas::GlyphAtlas;
use slimvim_render::frame::RenderFrame;
use winit::event::{ElementState, Ime, KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

/// Translate a `winit` `KeyEvent` and `ModifiersState` into a normalized `KeyChord`.
#[must_use]
pub fn winit_key_to_chord(event: &KeyEvent, modifiers: ModifiersState) -> Option<KeyChord> {
    let without_mods = event.key_without_modifiers();
    map_key_to_chord(&event.logical_key, &without_mods, event.state, modifiers)
}

/// Pure key translation helper testable without constructing platform-opaque `KeyEvent` values.
#[must_use]
pub fn map_key_to_chord(
    logical_key: &Key,
    key_without_modifiers: &Key,
    state: ElementState,
    modifiers: ModifiersState,
) -> Option<KeyChord> {
    if state != ElementState::Pressed {
        return None;
    }

    let mods = KeyModifiers {
        ctrl: modifiers.control_key(),
        alt: modifiers.alt_key(),
        shift: modifiers.shift_key(),
        meta: modifiers.super_key(),
    };

    // When Ctrl/Alt/Super are held on macOS, `logical_key` can contain Option/Control-remapped
    // glyphs (e.g. Option+S -> 'ß'). Prefer `key_without_modifiers` for shortcut matching.
    let key_source = if mods.ctrl || mods.alt || mods.meta {
        key_without_modifiers
    } else {
        logical_key
    };

    let key = translate_key(key_source).or_else(|| translate_key(logical_key))?;
    Some(KeyChord {
        key,
        modifiers: mods,
    })
}

fn translate_key(key: &Key) -> Option<KeyCode> {
    match key {
        Key::Named(named) => match named {
            NamedKey::Enter => Some(KeyCode::Enter),
            NamedKey::Tab => Some(KeyCode::Tab),
            NamedKey::Backspace => Some(KeyCode::Backspace),
            NamedKey::Delete => Some(KeyCode::Delete),
            NamedKey::Escape => Some(KeyCode::Escape),
            NamedKey::ArrowUp => Some(KeyCode::Up),
            NamedKey::ArrowDown => Some(KeyCode::Down),
            NamedKey::ArrowLeft => Some(KeyCode::Left),
            NamedKey::ArrowRight => Some(KeyCode::Right),
            NamedKey::Home => Some(KeyCode::Home),
            NamedKey::End => Some(KeyCode::End),
            NamedKey::PageUp => Some(KeyCode::PageUp),
            NamedKey::PageDown => Some(KeyCode::PageDown),
            NamedKey::Space => Some(KeyCode::Char(' ')),
            NamedKey::F1 => Some(KeyCode::F(1)),
            NamedKey::F2 => Some(KeyCode::F(2)),
            NamedKey::F3 => Some(KeyCode::F(3)),
            NamedKey::F4 => Some(KeyCode::F(4)),
            NamedKey::F5 => Some(KeyCode::F(5)),
            NamedKey::F6 => Some(KeyCode::F(6)),
            NamedKey::F7 => Some(KeyCode::F(7)),
            NamedKey::F8 => Some(KeyCode::F(8)),
            NamedKey::F9 => Some(KeyCode::F(9)),
            NamedKey::F10 => Some(KeyCode::F(10)),
            NamedKey::F11 => Some(KeyCode::F(11)),
            NamedKey::F12 => Some(KeyCode::F(12)),
            NamedKey::F13 => Some(KeyCode::F(13)),
            NamedKey::F14 => Some(KeyCode::F(14)),
            NamedKey::F15 => Some(KeyCode::F(15)),
            NamedKey::F16 => Some(KeyCode::F(16)),
            NamedKey::F17 => Some(KeyCode::F(17)),
            NamedKey::F18 => Some(KeyCode::F(18)),
            NamedKey::F19 => Some(KeyCode::F(19)),
            NamedKey::F20 => Some(KeyCode::F(20)),
            NamedKey::F21 => Some(KeyCode::F(21)),
            NamedKey::F22 => Some(KeyCode::F(22)),
            NamedKey::F23 => Some(KeyCode::F(23)),
            NamedKey::F24 => Some(KeyCode::F(24)),
            _ => None,
        },
        Key::Character(text) => {
            let mut chars = text.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            Some(KeyCode::Char(ch))
        }
        _ => None,
    }
}

/// Translate `winit` `Ime` events into semantic `EditIntent`s.
#[must_use]
pub fn ime_to_intent(
    ime: &Ime,
    _cursor_byte: usize,
    preedit_range: Option<(usize, usize)>,
) -> Option<EditIntent> {
    match ime {
        Ime::Commit(text) => {
            if text.is_empty() {
                return None;
            }
            if let Some((start_byte, end_byte)) = preedit_range {
                Some(EditIntent::Text(TextIntent::CompositionCommit {
                    start_byte,
                    end_byte,
                    text: text.clone(),
                }))
            } else {
                Some(EditIntent::Text(TextIntent::Insert { text: text.clone() }))
            }
        }
        Ime::Enabled | Ime::Disabled | Ime::Preedit(_, _) => None,
    }
}

/// Hit-test physical pixel coordinates `(x_px, y_px)` against the current `RenderFrame` and
/// `Workspace` projection to produce a `TextIntent::SetSelections` intent.
#[must_use]
pub fn mouse_to_intent(
    x_px: f64,
    y_px: f64,
    atlas: &GlyphAtlas,
    frame: &RenderFrame,
    workspace: &Workspace,
) -> Option<EditIntent> {
    let view = workspace.active_view()?;
    let buffer = workspace.buffer(view.buffer_id)?;
    let cw = f64::from(atlas.cell_width.max(1.0));
    let ch = f64::from(atlas.cell_height.max(1.0));

    let text_rows = RenderFrame::text_rows_for_total_rows(frame.rows);
    if text_rows == 0 {
        return None;
    }

    let visual_row = ((y_px.max(0.0) / ch).floor() as usize).min(text_rows.saturating_sub(1));
    let total_col = (x_px.max(0.0) / cw).floor() as usize;
    let text_col = total_col.saturating_sub(frame.gutter_cols);

    let text_cols = frame.cols.saturating_sub(frame.gutter_cols).max(1);
    let mut proj_view = view.clone();
    proj_view.viewport.width_cols = text_cols;
    proj_view.viewport.height_rows = text_rows;
    let projection = proj_view.project_viewport(buffer);

    let (logical_line, line_byte_col) = projection
        .visual_to_logical(buffer, visual_row, text_col)
        .or_else(|| {
            let last_row = projection.rows.len().checked_sub(1)?;
            projection.visual_to_logical(buffer, last_row, text_col)
        })?;

    let line_start = buffer.rope().line_to_byte(logical_line);
    let target_byte = buffer.clamp_byte_to_char_boundary(line_start.saturating_add(line_byte_col));

    Some(EditIntent::Text(TextIntent::SetSelections {
        selections: vec![Selection::cursor(target_byte)],
        primary_index: 0,
    }))
}

/// Convert `winit::event::MouseScrollDelta` into a signed line scroll delta
/// (positive scrolls down through the buffer, negative scrolls up).
#[must_use]
pub fn mouse_wheel_to_lines(delta: MouseScrollDelta, cell_height_px: f32) -> isize {
    let ch = f64::from(cell_height_px.max(1.0));
    match delta {
        MouseScrollDelta::LineDelta(_dx, dy) => (-dy).round() as isize,
        MouseScrollDelta::PixelDelta(pos) => (-pos.y / ch).round() as isize,
    }
}
