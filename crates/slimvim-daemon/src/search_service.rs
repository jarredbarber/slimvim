use std::collections::HashSet;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use slimvim_protocol::{
    ErrorCode, ProtocolError, RequestId, SearchMatch, SearchSubmatch, SystemResponse,
    SystemResponseEnvelope, Uri,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::file_service::{FileService, FileServiceError};
use crate::path_guard::{resolve_candidate_within_canon_root, resolve_child_in_verified_dir};

const DEFAULT_MAX_SEARCH_RESULTS: u64 = 10_000;
const MAX_WALK_DEPTH: usize = 64;
const MAX_WALK_FILES: usize = 20_000;
const SKIPPED_DIRS: &[&str] = &[".git", "node_modules", "target", ".hg", ".svn"];

#[derive(Debug, Clone)]
pub(crate) struct SearchParams {
    pub query: String,
    pub root: Option<Uri>,
    pub case_sensitive: bool,
    pub max_results: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RgEnvelope {
    #[serde(rename = "type")]
    kind: String,
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct RgMatchData {
    path: RgTextOrBytes,
    lines: RgTextOrBytes,
    line_number: Option<u64>,
    absolute_offset: Option<u64>,
    #[serde(default)]
    submatches: Vec<RgSubmatch>,
}

#[derive(Debug, Deserialize)]
struct RgTextOrBytes {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RgSubmatch {
    start: usize,
    end: usize,
}

pub(crate) async fn run_search(
    file_service: FileService,
    rg_bin: String,
    params: SearchParams,
    req_id: RequestId,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    if params.query.is_empty() || params.query.contains('\0') {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: "search query must not be empty or contain NUL".to_owned(),
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    let search_root = match resolve_search_root(&file_service, params.root.as_ref()) {
        Ok(root) => root,
        Err(err) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(err.to_protocol_error()),
                ))
                .await;
            return;
        }
    };

    let max_results = params
        .max_results
        .map_or(DEFAULT_MAX_SEARCH_RESULTS, u64::from);

    let mut cmd = Command::new(&rg_bin);
    cmd.arg("--json")
        .arg("--color=never")
        .arg("--max-filesize")
        .arg(file_service.max_file_bytes().to_string());
    for dir in SKIPPED_DIRS {
        cmd.arg("--glob").arg(format!("!{dir}"));
    }
    if params.case_sensitive {
        cmd.arg("--case-sensitive");
    } else {
        cmd.arg("--ignore-case");
    }
    cmd.arg("--")
        .arg(&params.query)
        .arg(&search_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match cmd.spawn() {
        Ok(child) => {
            run_rg_stream(
                child,
                file_service.canon_root().to_path_buf(),
                max_results,
                req_id,
                outbound_tx,
                &mut cancel_rx,
            )
            .await;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            run_fallback_walk_async(
                file_service,
                search_root,
                params.query,
                params.case_sensitive,
                max_results,
                req_id,
                outbound_tx,
                cancel_rx,
            )
            .await;
        }
        Err(err) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(ProtocolError {
                        code: ErrorCode::IoError,
                        message: format!("failed to spawn search binary '{rg_bin}': {err}"),
                        retryable: false,
                    }),
                ))
                .await;
        }
    }
}

fn resolve_search_root(
    file_service: &FileService,
    root: Option<&Uri>,
) -> Result<PathBuf, FileServiceError> {
    let Some(uri) = root else {
        return Ok(file_service.canon_root().to_path_buf());
    };
    if !uri.is_file() {
        return Err(FileServiceError::UnsupportedScheme);
    }
    let resolved =
        resolve_candidate_within_canon_root(file_service.canon_root(), Path::new(uri.path()))?;
    let _meta = std::fs::metadata(&resolved)?;
    Ok(resolved)
}

async fn run_rg_stream(
    mut child: tokio::process::Child,
    canon_root: PathBuf,
    max_results: u64,
    req_id: RequestId,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::Internal,
                    message: "failed to capture ripgrep stdout".to_owned(),
                    retryable: false,
                }),
            ))
            .await;
        return;
    };

    let stderr_handle = child.stderr.take().map(|stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.take(16 * 1024).read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_owned()
        })
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut total_matches: u64 = 0;
    let mut truncated = false;
    let mut canceled = *cancel_rx.borrow();

    while !canceled {
        let next_line = tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_err() || *cancel_rx.borrow() {
                    canceled = true;
                }
                break;
            }
            res = lines.next_line() => res,
        };

        let line = match next_line {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = outbound_tx
                    .send(SystemResponseEnvelope::new(
                        Some(req_id),
                        SystemResponse::Error(ProtocolError {
                            code: ErrorCode::IoError,
                            message: format!("error reading ripgrep output: {err}"),
                            retryable: false,
                        }),
                    ))
                    .await;
                return;
            }
        };

        if let Some(search_match) = parse_rg_match_line(&canon_root, &line) {
            if total_matches >= max_results {
                truncated = true;
                let _ = child.kill().await;
                break;
            }
            total_matches = total_matches.saturating_add(1);
            if outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id.clone()),
                    SystemResponse::SearchMatch(search_match),
                ))
                .await
                .is_err()
            {
                canceled = true;
                break;
            }
        }
    }

    if canceled {
        let _ = child.kill().await;
        let _ = child.wait().await;
        if let Some(h) = stderr_handle {
            h.abort();
        }
        return;
    }

    let status = child.wait().await;
    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if !truncated
        && total_matches == 0
        && let Ok(exit) = status
        && exit.code() == Some(2)
        && !stderr_text.is_empty()
    {
        let _ = outbound_tx
            .send(SystemResponseEnvelope::new(
                Some(req_id),
                SystemResponse::Error(ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: stderr_text,
                    retryable: false,
                }),
            ))
            .await;
        return;
    }

    let _ = outbound_tx
        .send(SystemResponseEnvelope::new(
            Some(req_id),
            SystemResponse::SearchDone {
                total_matches,
                truncated,
            },
        ))
        .await;
}

fn parse_rg_match_line(canon_root: &Path, line: &str) -> Option<SearchMatch> {
    let env: RgEnvelope = serde_json::from_str(line).ok()?;
    if env.kind != "match" {
        return None;
    }
    let data: RgMatchData = serde_json::from_value(env.data).ok()?;
    let raw_path = data.path.text?;
    let canon_path = resolve_candidate_within_canon_root(canon_root, Path::new(&raw_path)).ok()?;
    let uri = FileService::path_to_uri(&canon_path).ok()?;

    let raw_line = data.lines.text?;
    let line_text = strip_line_ending(&raw_line).to_owned();
    let max_len = line_text.len();

    let submatches: Vec<SearchSubmatch> = data
        .submatches
        .into_iter()
        .filter_map(|sub| {
            let start = sub.start.min(max_len);
            let end = sub.end.min(max_len).max(start);
            Some(SearchSubmatch {
                start: u32::try_from(start).ok()?,
                end: u32::try_from(end).ok()?,
            })
        })
        .collect();

    let column = submatches.first().map_or(0, |s| s.start);

    Some(SearchMatch {
        uri,
        line_number: data.line_number.unwrap_or(1),
        column,
        byte_offset: data.absolute_offset.unwrap_or(0),
        line_text,
        submatches,
    })
}

fn strip_line_ending(s: &str) -> &str {
    let no_lf = s.strip_suffix('\n').unwrap_or(s);
    no_lf.strip_suffix('\r').unwrap_or(no_lf)
}

#[allow(clippy::too_many_arguments)]
async fn run_fallback_walk_async(
    file_service: FileService,
    search_root: PathBuf,
    query: String,
    case_sensitive: bool,
    max_results: u64,
    req_id: RequestId,
    outbound_tx: mpsc::Sender<SystemResponseEnvelope>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let cancel_flag = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
    let cancel_flag_watcher = Arc::clone(&cancel_flag);
    let watcher_handle = tokio::spawn(async move {
        while cancel_rx.changed().await.is_ok() {
            if *cancel_rx.borrow() {
                cancel_flag_watcher.store(true, Ordering::Relaxed);
                break;
            }
        }
        cancel_flag_watcher.store(true, Ordering::Relaxed);
    });

    let req_id_clone = req_id.clone();
    let outbound_clone = outbound_tx.clone();
    let cancel_flag_walk = Arc::clone(&cancel_flag);

    let walk_res = tokio::task::spawn_blocking(move || {
        run_fallback_walk_blocking(
            &file_service,
            &search_root,
            &query,
            case_sensitive,
            max_results,
            &req_id_clone,
            &outbound_clone,
            &cancel_flag_walk,
        )
    })
    .await;

    watcher_handle.abort();

    if cancel_flag.load(Ordering::Relaxed) {
        return;
    }

    match walk_res {
        Ok((total_matches, truncated)) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::SearchDone {
                        total_matches,
                        truncated,
                    },
                ))
                .await;
        }
        Err(err) => {
            let _ = outbound_tx
                .send(SystemResponseEnvelope::new(
                    Some(req_id),
                    SystemResponse::Error(ProtocolError {
                        code: ErrorCode::Internal,
                        message: format!("fallback search failed: {err}"),
                        retryable: false,
                    }),
                ))
                .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_fallback_walk_blocking(
    file_service: &FileService,
    search_root: &Path,
    query: &str,
    case_sensitive: bool,
    max_results: u64,
    req_id: &RequestId,
    outbound_tx: &mpsc::Sender<SystemResponseEnvelope>,
    canceled: &AtomicBool,
) -> (u64, bool) {
    let mut total_matches: u64 = 0;
    let mut truncated = false;

    let Ok(root_meta) = std::fs::metadata(search_root) else {
        return (0, false);
    };

    if root_meta.is_file() {
        search_single_file(
            file_service,
            search_root,
            &root_meta,
            query,
            case_sensitive,
            max_results,
            req_id,
            outbound_tx,
            canceled,
            &mut total_matches,
            &mut truncated,
        );
        return (total_matches, truncated);
    }

    if !root_meta.is_dir() {
        return (0, false);
    }

    let canon_root = file_service.canon_root();
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(search_root.to_path_buf());
    let mut stack: Vec<(PathBuf, usize)> = vec![(search_root.to_path_buf(), 0)];
    let mut files_seen: usize = 0;

    while let Some((cur_dir, depth)) = stack.pop() {
        if canceled.load(Ordering::Relaxed) || truncated || files_seen >= MAX_WALK_FILES {
            break;
        }
        let Ok(read_dir) = std::fs::read_dir(&cur_dir) else {
            continue;
        };
        let mut children = Vec::new();
        for item in read_dir.flatten() {
            let name_os = item.file_name();
            if name_os.is_empty() {
                continue;
            }
            if let Some(name_str) = name_os.to_str()
                && SKIPPED_DIRS.contains(&name_str)
            {
                continue;
            }
            let Ok(lmeta) = std::fs::symlink_metadata(item.path()) else {
                continue;
            };
            let Ok((canon_child, child_meta)) =
                resolve_child_in_verified_dir(canon_root, &cur_dir, &name_os, &lmeta)
            else {
                continue;
            };
            children.push((canon_child, child_meta));
        }

        children.sort_by(|a, b| a.0.cmp(&b.0));

        // Push subdirectories in reverse order so lexicographically earlier dirs pop first.
        let mut files_here = Vec::new();
        let mut dirs_here = Vec::new();
        for (path, meta) in children {
            if meta.is_dir() {
                if depth < MAX_WALK_DEPTH && visited_dirs.insert(path.clone()) {
                    dirs_here.push((path, depth + 1));
                }
            } else if meta.is_file() {
                files_here.push((path, meta));
            }
        }

        for dir in dirs_here.into_iter().rev() {
            stack.push(dir);
        }

        for (file_path, file_meta) in files_here {
            if canceled.load(Ordering::Relaxed) || truncated || files_seen >= MAX_WALK_FILES {
                break;
            }
            files_seen = files_seen.saturating_add(1);
            search_single_file(
                file_service,
                &file_path,
                &file_meta,
                query,
                case_sensitive,
                max_results,
                req_id,
                outbound_tx,
                canceled,
                &mut total_matches,
                &mut truncated,
            );
        }
    }

    (total_matches, truncated)
}

#[allow(clippy::too_many_arguments)]
fn search_single_file(
    file_service: &FileService,
    path: &Path,
    meta: &std::fs::Metadata,
    query: &str,
    case_sensitive: bool,
    max_results: u64,
    req_id: &RequestId,
    outbound_tx: &mpsc::Sender<SystemResponseEnvelope>,
    canceled: &AtomicBool,
    total_matches: &mut u64,
    truncated: &mut bool,
) {
    let max_bytes = file_service.max_file_bytes();
    if meta.len() > max_bytes {
        return;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    if file
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return;
    }
    if bytes.len() as u64 > max_bytes || bytes.contains(&0) {
        return;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return;
    };
    let Ok(uri) = FileService::path_to_uri(path) else {
        return;
    };

    let mut byte_offset: u64 = 0;
    let mut line_number: u64 = 1;
    for raw_line in text.split_inclusive('\n') {
        if canceled.load(Ordering::Relaxed) {
            return;
        }
        let line_text = strip_line_ending(raw_line);
        let submatches = find_submatches(line_text, query, case_sensitive);
        if !submatches.is_empty() {
            if *total_matches >= max_results {
                *truncated = true;
                return;
            }
            *total_matches = total_matches.saturating_add(1);
            let column = submatches.first().map_or(0, |s| s.start);
            let search_match = SearchMatch {
                uri: uri.clone(),
                line_number,
                column,
                byte_offset,
                line_text: line_text.to_owned(),
                submatches,
            };
            if outbound_tx
                .blocking_send(SystemResponseEnvelope::new(
                    Some(req_id.clone()),
                    SystemResponse::SearchMatch(search_match),
                ))
                .is_err()
            {
                canceled.store(true, Ordering::Relaxed);
                return;
            }
        }
        byte_offset = byte_offset.saturating_add(raw_line.len() as u64);
        line_number = line_number.saturating_add(1);
    }
}

fn find_submatches(line: &str, query: &str, case_sensitive: bool) -> Vec<SearchSubmatch> {
    if query.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        return line
            .match_indices(query)
            .filter_map(|(start, matched)| {
                let end = start.saturating_add(matched.len());
                Some(SearchSubmatch {
                    start: u32::try_from(start).ok()?,
                    end: u32::try_from(end).ok()?,
                })
            })
            .collect();
    }

    if line.is_ascii() && query.is_ascii() {
        let lower_line = line.to_ascii_lowercase();
        let lower_query = query.to_ascii_lowercase();
        return lower_line
            .match_indices(&lower_query)
            .filter_map(|(start, matched)| {
                let end = start.saturating_add(matched.len());
                Some(SearchSubmatch {
                    start: u32::try_from(start).ok()?,
                    end: u32::try_from(end).ok()?,
                })
            })
            .collect();
    }

    let query_lower: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if query_lower.is_empty() {
        return Vec::new();
    }

    let mut line_chars: Vec<(usize, usize, char)> = Vec::new();
    for (byte_idx, ch) in line.char_indices() {
        let end_idx = byte_idx.saturating_add(ch.len_utf8());
        for lc in ch.to_lowercase() {
            line_chars.push((byte_idx, end_idx, lc));
        }
    }

    let qlen = query_lower.len();
    let mut matches = Vec::new();
    let mut i: usize = 0;
    while i.saturating_add(qlen) <= line_chars.len() {
        let end_pos = i.saturating_add(qlen);
        let first = line_chars.get(i);
        let last = line_chars.get(end_pos.saturating_sub(1));
        let is_char_start = first.is_some_and(|cur| {
            i == 0
                || line_chars
                    .get(i.saturating_sub(1))
                    .is_some_and(|prev| prev.0 != cur.0)
        });
        let is_char_end = last.is_some_and(|cur| {
            end_pos == line_chars.len()
                || line_chars.get(end_pos).is_some_and(|next| next.0 != cur.0)
        });
        let matched = is_char_start
            && is_char_end
            && line_chars.get(i..end_pos).is_some_and(|window| {
                window
                    .iter()
                    .zip(query_lower.iter())
                    .all(|((_, _, a), b)| a == b)
            });
        if matched
            && let (Some((start, _, _)), Some((_, end, _))) = (first, last)
            && *end > *start
            && let (Ok(s32), Ok(e32)) = (u32::try_from(*start), u32::try_from(*end))
        {
            matches.push(SearchSubmatch {
                start: s32,
                end: e32,
            });
            i = end_pos;
        } else {
            i = i.saturating_add(1);
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::find_submatches;
    use slimvim_protocol::SearchSubmatch;

    #[test]
    fn find_submatches_guards_unicode_multi_codepoint_lowercase_expansion() {
        // U+0130 ('İ') expands to ['i', '\u{0307}'] under char::to_lowercase().
        // Searching "i" or "\u{0307}" must never emit a zero-width (start == end) or mid-char submatch.
        assert!(find_submatches("İ", "i", false).is_empty());
        assert!(find_submatches("İ", "\u{0307}", false).is_empty());
        assert_eq!(
            find_submatches("İaİ", "İ", false),
            vec![
                SearchSubmatch { start: 0, end: 2 },
                SearchSubmatch { start: 3, end: 5 },
            ]
        );
        assert_eq!(
            find_submatches("İa", "İa", false),
            vec![SearchSubmatch { start: 0, end: 3 }]
        );
    }
}
