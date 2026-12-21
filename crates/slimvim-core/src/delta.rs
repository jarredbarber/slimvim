use crate::{BufferRevision, MappingBias, StaleRevisionError};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Default maximum number of `(BufferRevision, EditDelta)` transitions retained.
pub const DEFAULT_DELTA_RING_CAPACITY: usize = 256;

/// Atomic replacement operation in pre-edit UTF-8 byte coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextChange {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub inserted_text: String,
}

impl TextChange {
    #[must_use]
    pub fn new(start_byte: usize, old_end_byte: usize, inserted_text: impl Into<String>) -> Self {
        Self {
            start_byte,
            old_end_byte,
            inserted_text: inserted_text.into(),
        }
    }
}

/// Compact span change used for forward position mapping without storing inserted text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSpanChange {
    pub old_start_byte: usize,
    pub old_end_byte: usize,
    pub new_len_bytes: usize,
}

/// Normalized ascending non-overlapping delta transforming `from_rev` into `to_rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditDelta {
    pub from_rev: BufferRevision,
    pub to_rev: BufferRevision,
    pub spans: Vec<TextSpanChange>,
}

impl EditDelta {
    #[must_use]
    pub fn empty(from_rev: BufferRevision, to_rev: BufferRevision) -> Self {
        Self {
            from_rev,
            to_rev,
            spans: Vec::new(),
        }
    }

    #[must_use]
    pub fn from_sorted_changes(
        from_rev: BufferRevision,
        to_rev: BufferRevision,
        changes: &[TextChange],
    ) -> Self {
        let spans = changes
            .iter()
            .map(|c| TextSpanChange {
                old_start_byte: c.start_byte,
                old_end_byte: c.old_end_byte,
                new_len_bytes: c.inserted_text.len(),
            })
            .collect();
        Self {
            from_rev,
            to_rev,
            spans,
        }
    }

    /// Map a pre-edit byte offset forward across this delta.
    #[must_use]
    pub fn map_byte(&self, byte_offset: usize, bias: MappingBias) -> usize {
        let mut shift: isize = 0;
        for span in &self.spans {
            if byte_offset < span.old_start_byte {
                return apply_shift(byte_offset, shift);
            }
            if byte_offset < span.old_end_byte
                || (byte_offset == span.old_start_byte && span.old_start_byte == span.old_end_byte)
            {
                let base = apply_shift(span.old_start_byte, shift);
                return match bias {
                    MappingBias::Left => base,
                    MappingBias::Right => base.saturating_add(span.new_len_bytes),
                };
            }
            if byte_offset == span.old_end_byte {
                // Exactly at the end of a non-empty replacement:
                // Left keeps it before any right-shifted remainder, Right places after replacement.
                let base = apply_shift(span.old_start_byte, shift);
                return base.saturating_add(span.new_len_bytes);
            }
            let old_len = span.old_end_byte.saturating_sub(span.old_start_byte) as isize;
            let new_len = span.new_len_bytes as isize;
            shift = shift.saturating_add(new_len.saturating_sub(old_len));
        }
        apply_shift(byte_offset, shift)
    }

    /// Map a pre-edit byte range `[start_byte, end_byte]` forward across this delta.
    #[must_use]
    pub fn map_range(
        &self,
        start_byte: usize,
        end_byte: usize,
        start_bias: MappingBias,
        end_bias: MappingBias,
    ) -> (usize, usize) {
        let mapped_start = self.map_byte(start_byte, start_bias);
        let mapped_end = self.map_byte(end_byte, end_bias).max(mapped_start);
        (mapped_start, mapped_end)
    }
}

fn apply_shift(offset: usize, shift: isize) -> usize {
    if shift >= 0 {
        offset.saturating_add(shift as usize)
    } else {
        offset.saturating_sub(shift.unsigned_abs())
    }
}

/// Bounded ring buffer of `(BufferRevision, EditDelta)` entries.
/// Each entry transitions `delta.from_rev` -> `to_rev`.
#[derive(Debug, Clone)]
pub struct DeltaRing {
    capacity: usize,
    entries: VecDeque<(BufferRevision, EditDelta)>,
}

impl DeltaRing {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::with_capacity(capacity.min(1024)),
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, to_rev: BufferRevision, delta: EditDelta) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((to_rev, delta));
    }

    #[must_use]
    pub fn oldest_supported_rev(&self, current_rev: BufferRevision) -> BufferRevision {
        self.entries
            .front()
            .map_or(current_rev, |(_, delta)| delta.from_rev)
    }

    /// Map a byte offset computed against `from_rev` forward to `current_rev`.
    pub fn map_byte_from(
        &self,
        from_rev: BufferRevision,
        current_rev: BufferRevision,
        byte_offset: usize,
        bias: MappingBias,
    ) -> Result<usize, StaleRevisionError> {
        let (mapped, _) =
            self.map_range_from(from_rev, current_rev, byte_offset, byte_offset, bias, bias)?;
        Ok(mapped)
    }

    /// Map a byte range computed against `from_rev` forward to `current_rev`.
    pub fn map_range_from(
        &self,
        from_rev: BufferRevision,
        current_rev: BufferRevision,
        start_byte: usize,
        end_byte: usize,
        start_bias: MappingBias,
        end_bias: MappingBias,
    ) -> Result<(usize, usize), StaleRevisionError> {
        if from_rev > current_rev {
            return Err(StaleRevisionError::Future {
                requested: from_rev,
                current: current_rev,
            });
        }
        if from_rev == current_rev {
            let end = end_byte.max(start_byte);
            return Ok((start_byte, end));
        }
        let oldest = self.oldest_supported_rev(current_rev);
        if from_rev < oldest || self.entries.is_empty() {
            return Err(StaleRevisionError::Stale {
                requested: from_rev,
                oldest_available: oldest,
                current: current_rev,
            });
        }

        let mut cur_start = start_byte;
        let mut cur_end = end_byte.max(start_byte);
        let mut cursor_rev = from_rev;

        for (to_rev, delta) in &self.entries {
            if delta.from_rev < cursor_rev {
                continue;
            }
            if delta.from_rev != cursor_rev {
                return Err(StaleRevisionError::Stale {
                    requested: from_rev,
                    oldest_available: oldest,
                    current: current_rev,
                });
            }
            (cur_start, cur_end) = delta.map_range(cur_start, cur_end, start_bias, end_bias);
            cursor_rev = *to_rev;
            if cursor_rev == current_rev {
                return Ok((cur_start, cur_end));
            }
        }

        if cursor_rev == current_rev {
            Ok((cur_start, cur_end))
        } else {
            Err(StaleRevisionError::Stale {
                requested: from_rev,
                oldest_available: oldest,
                current: current_rev,
            })
        }
    }
}
