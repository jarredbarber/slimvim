use crate::{
    BufferRevision, CoreError, EditOrigin, SelectionSet, TextChange, Transaction, Viewport,
    Workspace,
};
use serde::{Deserialize, Serialize};
use slimvim_protocol::{BaseRevision, Uri};
use std::collections::BTreeMap;
use thiserror::Error;

const WAL_MAGIC: [u8; 4] = *b"SVWL";
const WAL_FORMAT_VERSION: u8 = 1;
const WAL_HEADER_LEN: usize = 14;
const MAX_WAL_FRAME_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Clean baseline snapshot recorded when a buffer first transitions to dirty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalSnapshot {
    pub uri: Uri,
    pub base_revision: Option<BaseRevision>,
    pub language_id: Option<String>,
    pub base_text: String,
    pub base_buffer_revision: BufferRevision,
    pub selections: SelectionSet,
    pub viewport: Viewport,
}

/// Transaction payload kind stored in a WAL entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WalTxKind {
    Apply {
        origin: EditOrigin,
        changes: Vec<TextChange>,
        selection_update: Option<SelectionSet>,
        viewport_update: Option<Viewport>,
        record_undo: bool,
        mark_dirty: Option<bool>,
        base_revision_update: Option<Option<BaseRevision>>,
    },
    Undo,
    Redo,
    RedoBranch {
        branch_index: usize,
    },
}

/// Ordered transaction entry appended to the WAL after a buffer's base snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalTxEntry {
    pub uri: Uri,
    pub seq: u64,
    pub from_rev: BufferRevision,
    pub to_rev: BufferRevision,
    pub kind: WalTxKind,
}

/// Framed WAL record persisted in OPFS or IndexedDB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WalRecord {
    Snapshot(WalSnapshot),
    Tx(WalTxEntry),
    Clear { uri: Uri },
}

/// Errors produced when encoding or replaying WAL records.
#[derive(Debug, Error)]
pub enum WalError {
    #[error("failed to serialize WAL record: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("WAL frame payload exceeds max size ({size} bytes)")]
    FrameTooLarge { size: usize },
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Result of decoding a binary WAL stream, preserving all valid prefix records
/// before any truncated or corrupt tail.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WalDecodeResult {
    pub records: Vec<WalRecord>,
    pub valid_bytes: usize,
    pub truncated_tail_bytes: usize,
    pub had_corrupt_tail: bool,
}

/// Summary returned after replaying WAL records into a `Workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WalReplayReport {
    pub restored_uris: Vec<Uri>,
    pub active_uri: Option<Uri>,
    pub applied_tx_count: usize,
    pub had_corrupt_tail: bool,
    pub truncated_tail_bytes: usize,
}

/// Encode one `WalRecord` into a length-prefixed, CRC32-verified binary frame:
/// `[SVWL (4B)][version (1B)][flags (1B)][payload_len u32 LE (4B)][crc32 u32 LE (4B)][json payload]`.
pub fn encode_wal_frame(record: &WalRecord) -> Result<Vec<u8>, WalError> {
    let payload = serde_json::to_vec(record)?;
    if payload.len() > MAX_WAL_FRAME_PAYLOAD_BYTES {
        return Err(WalError::FrameTooLarge {
            size: payload.len(),
        });
    }
    let len_u32 = u32::try_from(payload.len()).map_err(|_| WalError::FrameTooLarge {
        size: payload.len(),
    })?;
    let crc = crc32_ieee(&payload);

    let mut out = Vec::with_capacity(WAL_HEADER_LEN.saturating_add(payload.len()));
    out.extend_from_slice(&WAL_MAGIC);
    out.push(WAL_FORMAT_VERSION);
    out.push(0);
    out.extend_from_slice(&len_u32.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Encode a slice of `WalRecord`s sequentially into a single WAL byte stream.
pub fn encode_wal_frames(records: &[WalRecord]) -> Result<Vec<u8>, WalError> {
    let mut out = Vec::new();
    for record in records {
        let frame = encode_wal_frame(record)?;
        out.extend_from_slice(&frame);
    }
    Ok(out)
}

/// Decode all valid framed `WalRecord`s from `bytes`, stopping safely without panic
/// at the first truncated or CRC/JSON-corrupted tail record.
#[must_use]
pub fn decode_wal_frames(bytes: &[u8]) -> WalDecodeResult {
    let mut records = Vec::new();
    let mut offset = 0usize;

    while offset < bytes.len() {
        let Some(header) = bytes.get(offset..offset.saturating_add(WAL_HEADER_LEN)) else {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        };

        let magic_ok = header.get(0..4) == Some(WAL_MAGIC.as_slice());
        let version_ok = header.get(4).copied() == Some(WAL_FORMAT_VERSION);
        let len_bytes: Option<[u8; 4]> = header.get(6..10).and_then(|s| s.try_into().ok());
        let crc_bytes: Option<[u8; 4]> = header.get(10..14).and_then(|s| s.try_into().ok());

        let (Some(len_arr), Some(crc_arr)) = (len_bytes, crc_bytes) else {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        };

        if !magic_ok || !version_ok {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        }

        let payload_len = u32::from_le_bytes(len_arr) as usize;
        if payload_len > MAX_WAL_FRAME_PAYLOAD_BYTES {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        }

        let payload_start = offset.saturating_add(WAL_HEADER_LEN);
        let Some(payload_end) = payload_start.checked_add(payload_len) else {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        };

        let Some(payload) = bytes.get(payload_start..payload_end) else {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        };

        let expected_crc = u32::from_le_bytes(crc_arr);
        if crc32_ieee(payload) != expected_crc {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        }

        let Ok(record) = serde_json::from_slice::<WalRecord>(payload) else {
            return WalDecodeResult {
                records,
                valid_bytes: offset,
                truncated_tail_bytes: bytes.len().saturating_sub(offset),
                had_corrupt_tail: true,
            };
        };

        records.push(record);
        offset = payload_end;
    }

    WalDecodeResult {
        records,
        valid_bytes: offset,
        truncated_tail_bytes: 0,
        had_corrupt_tail: false,
    }
}

struct PendingBufferLog {
    snapshot: WalSnapshot,
    entries: Vec<WalTxEntry>,
}

/// Replay an ordered sequence of decoded `WalRecord`s into `workspace`, restoring
/// base snapshots, revisions, `base_revision`, `dirty` state, `SelectionSet`, and `UndoTree`.
pub fn replay_wal_records(
    workspace: &mut Workspace,
    records: &[WalRecord],
) -> Result<WalReplayReport, WalError> {
    let mut per_uri: BTreeMap<Uri, PendingBufferLog> = BTreeMap::new();
    let mut order: Vec<Uri> = Vec::new();

    for record in records {
        match record {
            WalRecord::Snapshot(snap) => {
                if !per_uri.contains_key(&snap.uri) {
                    order.push(snap.uri.clone());
                }
                per_uri.insert(
                    snap.uri.clone(),
                    PendingBufferLog {
                        snapshot: snap.clone(),
                        entries: Vec::new(),
                    },
                );
            }
            WalRecord::Tx(entry) => {
                if let Some(log) = per_uri.get_mut(&entry.uri) {
                    log.entries.push(entry.clone());
                }
            }
            WalRecord::Clear { uri } => {
                per_uri.remove(uri);
                order.retain(|u| u != uri);
            }
        }
    }

    let mut report = WalReplayReport::default();

    for uri in order {
        let Some(log) = per_uri.remove(&uri) else {
            continue;
        };

        let snap = log.snapshot;
        let (buf_id, view_id) = workspace.replace_or_open_buffer(
            snap.uri.clone(),
            &snap.base_text,
            snap.base_revision.clone(),
            snap.base_buffer_revision,
            snap.language_id.as_deref(),
        )?;

        let init_view_tx = Transaction::builder(buf_id)
            .target_view(view_id)
            .origin(EditOrigin::System)
            .record_undo(false)
            .set_selections(snap.selections.clone())
            .viewport(snap.viewport)
            .build();
        workspace.apply_transaction(init_view_tx)?;

        for entry in log.entries {
            let current_rev = workspace
                .buffer(buf_id)
                .map_or(BufferRevision(0), crate::Buffer::revision);
            if entry.from_rev != current_rev {
                // Skip duplicate/already-applied entries or stop if sequence diverges.
                if entry.to_rev <= current_rev {
                    continue;
                }
                break;
            }

            match entry.kind {
                WalTxKind::Apply {
                    origin,
                    changes,
                    selection_update,
                    viewport_update,
                    record_undo,
                    mark_dirty,
                    base_revision_update,
                } => {
                    let mut builder = Transaction::builder(buf_id)
                        .target_view(view_id)
                        .origin(origin)
                        .changes(changes)
                        .record_undo(record_undo);
                    if let Some(sel) = selection_update {
                        builder = builder.set_selections(sel);
                    }
                    if let Some(vp) = viewport_update {
                        builder = builder.viewport(vp);
                    }
                    if let Some(dirty) = mark_dirty {
                        builder = builder.mark_dirty(dirty);
                    }
                    if let Some(base_upd) = base_revision_update {
                        builder = builder.base_revision(base_upd);
                    }
                    workspace.apply_transaction(builder.build())?;
                }
                WalTxKind::Undo => {
                    workspace.undo(view_id)?;
                }
                WalTxKind::Redo => {
                    workspace.redo(view_id)?;
                }
                WalTxKind::RedoBranch { branch_index } => {
                    workspace.redo_branch(view_id, branch_index)?;
                }
            }
            report.applied_tx_count = report.applied_tx_count.saturating_add(1);
        }

        // Ensure restored WAL buffers remain flagged dirty even if snapshot had zero tx entries.
        let is_dirty = workspace
            .buffer(buf_id)
            .is_some_and(crate::Buffer::is_dirty);
        if !is_dirty {
            let mark = Transaction::builder(buf_id)
                .target_view(view_id)
                .origin(EditOrigin::System)
                .record_undo(false)
                .mark_dirty(true)
                .build();
            workspace.apply_transaction(mark)?;
        }

        report.active_uri = Some(snap.uri.clone());
        report.restored_uris.push(snap.uri);
    }

    Ok(report)
}

/// Decode and replay a binary WAL stream into `workspace`.
pub fn replay_wal_bytes(
    workspace: &mut Workspace,
    bytes: &[u8],
) -> Result<WalReplayReport, WalError> {
    let decoded = decode_wal_frames(bytes);
    let mut report = replay_wal_records(workspace, &decoded.records)?;
    report.had_corrupt_tail = decoded.had_corrupt_tail;
    report.truncated_tail_bytes = decoded.truncated_tail_bytes;
    Ok(report)
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
