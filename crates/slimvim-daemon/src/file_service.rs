use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use slimvim_protocol::{
    BaseRevision, ConflictInfo, ErrorCode, FileMetadata, ProtocolError, SystemResponse, Uri,
};
use tempfile::NamedTempFile;

use crate::path_guard::{
    PathGuardError, canonicalize_root, resolve_candidate_within_canon_root,
    resolve_child_in_verified_dir, resolve_target_within_canon_root,
};

const MAX_CACHE_ENTRIES: usize = 8_192;
const MAX_LIST_ENTRIES: usize = 15_000;
const MAX_LIST_DEPTH: usize = 64;

#[derive(Debug)]
pub enum FileServiceError {
    Guard(PathGuardError),
    UnsupportedScheme,
    NotDirectory,
    IsDirectory,
    BinaryFile,
    TooLarge { size: u64, limit: u64 },
    PermissionDenied,
    InvalidTarget(String),
    Io(io::Error),
}

impl From<PathGuardError> for FileServiceError {
    fn from(err: PathGuardError) -> Self {
        Self::Guard(err)
    }
}

impl From<io::Error> for FileServiceError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::PermissionDenied {
            Self::PermissionDenied
        } else {
            Self::Io(err)
        }
    }
}

impl From<AtomicWriteError> for FileServiceError {
    fn from(err: AtomicWriteError) -> Self {
        match err {
            AtomicWriteError::AlreadyExists => {
                Self::InvalidTarget("target file already exists".to_owned())
            }
            AtomicWriteError::Io(io_err) => io_err.into(),
        }
    }
}

impl std::fmt::Display for FileServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_protocol_error().message)
    }
}

impl std::error::Error for FileServiceError {}

impl FileServiceError {
    #[must_use]
    pub fn to_protocol_error(&self) -> ProtocolError {
        match self {
            Self::Guard(PathGuardError::InvalidPath | PathGuardError::NotRegularFile) => {
                ProtocolError {
                    code: ErrorCode::InvalidRequest,
                    message: self.message(),
                    retryable: false,
                }
            }
            Self::Guard(PathGuardError::Traversal | PathGuardError::OutsideRoot) => ProtocolError {
                code: ErrorCode::PathOutsideRoot,
                message: "path resolves outside workspace root".to_owned(),
                retryable: false,
            },
            Self::Guard(PathGuardError::NotFound) => ProtocolError {
                code: ErrorCode::NotFound,
                message: "path not found".to_owned(),
                retryable: false,
            },
            Self::Guard(PathGuardError::Io(err)) | Self::Io(err) => match err.kind() {
                io::ErrorKind::NotFound => ProtocolError {
                    code: ErrorCode::NotFound,
                    message: err.to_string(),
                    retryable: false,
                },
                io::ErrorKind::PermissionDenied => ProtocolError {
                    code: ErrorCode::PermissionDenied,
                    message: err.to_string(),
                    retryable: false,
                },
                _ => ProtocolError {
                    code: ErrorCode::IoError,
                    message: err.to_string(),
                    retryable: true,
                },
            },
            Self::UnsupportedScheme => ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "only file:// URIs are supported by slimvim-daemon".to_owned(),
                retryable: false,
            },
            Self::NotDirectory => ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "path is not a directory".to_owned(),
                retryable: false,
            },
            Self::IsDirectory => ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: "path is a directory".to_owned(),
                retryable: false,
            },
            Self::BinaryFile => ProtocolError {
                code: ErrorCode::BinaryFile,
                message: "file is not valid UTF-8".to_owned(),
                retryable: false,
            },
            Self::TooLarge { size, limit } => ProtocolError {
                code: ErrorCode::FileTooLarge,
                message: format!("file size ({size} bytes) exceeds limit ({limit} bytes)"),
                retryable: false,
            },
            Self::PermissionDenied => ProtocolError {
                code: ErrorCode::PermissionDenied,
                message: "permission denied".to_owned(),
                retryable: false,
            },
            Self::InvalidTarget(msg) => ProtocolError {
                code: ErrorCode::InvalidRequest,
                message: msg.clone(),
                retryable: false,
            },
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Guard(err) => err.to_string(),
            Self::InvalidTarget(msg) => msg.clone(),
            _ => "file operation failed".to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
struct CachedRevision {
    mtime: Option<SystemTime>,
    byte_len: u64,
    base_revision: BaseRevision,
}

/// Thread-safe `mtime` + `byte_len` cache that skips re-hashing unchanged files.
///
/// When `mtime` differs, callers fall back to SHA-256 verification so touching a file
/// without changing its contents never produces a false conflict.
#[derive(Debug, Default)]
pub struct RevisionCache {
    entries: RwLock<HashMap<PathBuf, CachedRevision>>,
    hash_computations: AtomicU64,
}

impl RevisionCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn get_if_fresh(&self, path: &Path, meta: &std::fs::Metadata) -> Option<BaseRevision> {
        let mtime = meta.modified().ok()?;
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.get(path)?;
        if entry.byte_len == meta.len() && entry.mtime == Some(mtime) {
            Some(entry.base_revision.clone())
        } else {
            None
        }
    }

    pub fn insert(&self, path: PathBuf, mtime: Option<SystemTime>, base_revision: BaseRevision) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&path) {
            guard.clear();
        }
        guard.insert(
            path,
            CachedRevision {
                mtime,
                byte_len: base_revision.byte_len,
                base_revision,
            },
        );
    }

    pub fn invalidate(&self, path: &Path) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(path);
    }

    #[cfg(test)]
    pub(crate) fn hash_computations(&self) -> u64 {
        self.hash_computations.load(Ordering::Relaxed)
    }

    fn record_hash(&self) {
        self.hash_computations.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
struct PathWriteLocks {
    locks: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
}

impl PathWriteLocks {
    fn acquire(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.get(path).and_then(Weak::upgrade) {
            return existing;
        }
        let mutex = Arc::new(Mutex::new(()));
        guard.insert(path.to_path_buf(), Arc::downgrade(&mutex));
        mutex
    }

    fn release_if_unused(&self, path: &Path, mutex: &Arc<Mutex<()>>) {
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(weak) = guard.get(path)
            && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(mutex))
            && Arc::strong_count(mutex) == 1
        {
            guard.remove(path);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

struct PathWriteLease<'a> {
    table: &'a PathWriteLocks,
    path: PathBuf,
    mutex: Arc<Mutex<()>>,
}

impl<'a> PathWriteLease<'a> {
    fn lock(table: &'a PathWriteLocks, path: &Path) -> Self {
        let mutex = table.acquire(path);
        Self {
            table,
            path: path.to_path_buf(),
            mutex,
        }
    }
}

impl Drop for PathWriteLease<'_> {
    fn drop(&mut self) {
        self.table.release_if_unused(&self.path, &self.mutex);
    }
}

/// Workspace-contained `file://` filesystem service.
#[derive(Debug, Clone)]
pub struct FileService {
    canon_root: PathBuf,
    max_file_bytes: u64,
    revision_cache: Arc<RevisionCache>,
    write_locks: Arc<PathWriteLocks>,
}

impl FileService {
    pub fn new(workspace_root: &Path, max_file_bytes: u64) -> Result<Self, FileServiceError> {
        let canon_root = canonicalize_root(workspace_root)?;
        let meta = std::fs::metadata(&canon_root)?;
        if !meta.is_dir() {
            return Err(FileServiceError::NotDirectory);
        }
        Ok(Self {
            canon_root,
            max_file_bytes,
            revision_cache: Arc::new(RevisionCache::new()),
            write_locks: Arc::new(PathWriteLocks::default()),
        })
    }

    #[must_use]
    pub fn canon_root(&self) -> &Path {
        &self.canon_root
    }

    #[must_use]
    pub const fn max_file_bytes(&self) -> u64 {
        self.max_file_bytes
    }

    fn ensure_file_uri(uri: &Uri) -> Result<(), FileServiceError> {
        if uri.is_file() {
            Ok(())
        } else {
            Err(FileServiceError::UnsupportedScheme)
        }
    }

    pub(crate) fn path_to_uri(path: &Path) -> Result<Uri, FileServiceError> {
        Uri::file(&path.to_string_lossy())
            .map_err(|err| FileServiceError::InvalidTarget(err.to_string()))
    }

    fn modified_unix_ms(meta: &std::fs::Metadata) -> Option<u64> {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u64::try_from(d.as_millis()).ok())
    }

    fn build_metadata(
        uri: Uri,
        meta: &std::fs::Metadata,
        base_revision: Option<BaseRevision>,
    ) -> FileMetadata {
        let is_dir = meta.is_dir();
        FileMetadata {
            uri,
            byte_len: if is_dir { 0 } else { meta.len() },
            modified_unix_ms: Self::modified_unix_ms(meta),
            base_revision,
            is_dir,
            readonly: meta.permissions().readonly(),
        }
    }

    fn compute_or_get_revision(
        &self,
        canon_path: &Path,
        meta: &std::fs::Metadata,
    ) -> Result<BaseRevision, FileServiceError> {
        if let Some(cached) = self.revision_cache.get_if_fresh(canon_path, meta) {
            return Ok(cached);
        }

        self.revision_cache.record_hash();
        let rev = compute_base_revision_streaming(canon_path)?;
        self.revision_cache
            .insert(canon_path.to_path_buf(), meta.modified().ok(), rev.clone());
        Ok(rev)
    }

    /// Computes `FileMetadata` for an already-canonicalized workspace path.
    pub fn stat_canon(&self, canon_path: &Path) -> Result<FileMetadata, FileServiceError> {
        let meta = std::fs::metadata(canon_path)?;
        let uri = Self::path_to_uri(canon_path)?;
        let base_revision = if meta.is_file() && meta.len() <= self.max_file_bytes {
            Some(self.compute_or_get_revision(canon_path, &meta)?)
        } else {
            None
        };
        Ok(Self::build_metadata(uri, &meta, base_revision))
    }

    pub fn stat(&self, uri: &Uri) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(uri)?;
        let canon_path =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        let metadata = self.stat_canon(&canon_path)?;
        Ok(SystemResponse::Stat(metadata))
    }

    pub fn read(&self, uri: &Uri) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(uri)?;
        let canon_path =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        let file = std::fs::File::open(&canon_path)?;
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(FileServiceError::IsDirectory);
        }
        if !meta.is_file() {
            return Err(FileServiceError::Guard(PathGuardError::NotRegularFile));
        }
        let disk_len = meta.len();
        if disk_len > self.max_file_bytes {
            return Err(FileServiceError::TooLarge {
                size: disk_len,
                limit: self.max_file_bytes,
            });
        }

        let mut bytes = Vec::with_capacity(usize::try_from(disk_len).unwrap_or(0));
        file.take(self.max_file_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        let actual_len = bytes.len() as u64;
        if actual_len > self.max_file_bytes {
            return Err(FileServiceError::TooLarge {
                size: actual_len,
                limit: self.max_file_bytes,
            });
        }

        let content = String::from_utf8(bytes).map_err(|_| FileServiceError::BinaryFile)?;
        self.revision_cache.record_hash();
        let base_revision = BaseRevision::new(actual_len, sha256_hex(content.as_bytes()));
        self.revision_cache.insert(
            canon_path.clone(),
            meta.modified().ok(),
            base_revision.clone(),
        );

        let canon_uri = Self::path_to_uri(&canon_path)?;
        let metadata = Self::build_metadata(canon_uri.clone(), &meta, Some(base_revision.clone()));
        Ok(SystemResponse::Read {
            uri: canon_uri,
            content,
            base_revision,
            metadata,
        })
    }

    pub fn write_cas(
        &self,
        uri: &Uri,
        expected_base: Option<BaseRevision>,
        content: &str,
    ) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(uri)?;
        let payload_bytes = content.as_bytes();
        let payload_len = payload_bytes.len() as u64;
        if payload_len > self.max_file_bytes {
            return Err(FileServiceError::TooLarge {
                size: payload_len,
                limit: self.max_file_bytes,
            });
        }

        let target = resolve_target_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        if target == self.canon_root {
            return Err(FileServiceError::IsDirectory);
        }
        let parent_dir = target.parent().ok_or_else(|| {
            FileServiceError::InvalidTarget("target path has no parent directory".to_owned())
        })?;
        let target_uri = Self::path_to_uri(&target)?;

        let path_lease = PathWriteLease::lock(&self.write_locks, &target);
        let _write_guard = path_lease
            .mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        match std::fs::metadata(&target) {
            Ok(meta) => {
                if meta.is_dir() {
                    return Err(FileServiceError::IsDirectory);
                }
                if !meta.is_file() {
                    return Err(FileServiceError::Guard(PathGuardError::NotRegularFile));
                }

                let current_base = self.compute_or_get_revision(&target, &meta)?;
                if expected_base.as_ref() != Some(&current_base) {
                    return Ok(SystemResponse::WriteCasConflict(ConflictInfo {
                        uri: target_uri,
                        expected_base,
                        current_base: Some(current_base),
                        exists: true,
                        message: "file revision mismatch on disk".to_owned(),
                    }));
                }

                if meta.permissions().readonly() {
                    return Err(FileServiceError::PermissionDenied);
                }

                write_atomic_temp(
                    parent_dir,
                    &target,
                    payload_bytes,
                    Some(meta.permissions()),
                    false,
                )?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if expected_base.is_some() {
                    return Ok(SystemResponse::WriteCasConflict(ConflictInfo {
                        uri: target_uri,
                        expected_base,
                        current_base: None,
                        exists: false,
                        message: "file does not exist on disk".to_owned(),
                    }));
                }

                match write_atomic_temp(parent_dir, &target, payload_bytes, None, true) {
                    Ok(()) => {}
                    Err(AtomicWriteError::AlreadyExists) => {
                        let current_base = std::fs::metadata(&target)
                            .ok()
                            .and_then(|m| self.compute_or_get_revision(&target, &m).ok());
                        return Ok(SystemResponse::WriteCasConflict(ConflictInfo {
                            uri: target_uri,
                            expected_base: None,
                            current_base,
                            exists: true,
                            message: "file already exists on disk".to_owned(),
                        }));
                    }
                    Err(AtomicWriteError::Io(io_err)) => return Err(io_err.into()),
                }
            }
            Err(err) => return Err(err.into()),
        }

        let new_meta = std::fs::metadata(&target)?;
        self.revision_cache.record_hash();
        let new_base = BaseRevision::new(payload_len, sha256_hex(payload_bytes));
        self.revision_cache
            .insert(target, new_meta.modified().ok(), new_base.clone());
        let metadata = Self::build_metadata(target_uri.clone(), &new_meta, Some(new_base.clone()));
        Ok(SystemResponse::WriteCasOk {
            uri: target_uri,
            base_revision: new_base,
            metadata,
        })
    }

    pub fn list(&self, uri: &Uri, recursive: bool) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(uri)?;
        let canon_dir =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        let dir_meta = std::fs::metadata(&canon_dir)?;
        if !dir_meta.is_dir() {
            return Err(FileServiceError::NotDirectory);
        }

        let mut entries = Vec::new();
        let mut visited_dirs = HashSet::new();
        visited_dirs.insert(canon_dir.clone());
        let mut queue: Vec<(PathBuf, usize)> = vec![(canon_dir.clone(), 0)];

        while let Some((cur_dir, depth)) = queue.pop() {
            if entries.len() >= MAX_LIST_ENTRIES {
                break;
            }
            let Ok(read_dir) = std::fs::read_dir(&cur_dir) else {
                continue;
            };
            for item in read_dir {
                if entries.len() >= MAX_LIST_ENTRIES {
                    break;
                }
                let Ok(dir_entry) = item else {
                    continue;
                };
                let name_os = dir_entry.file_name();
                if name_os.is_empty() {
                    continue;
                }
                let Ok(lmeta) = std::fs::symlink_metadata(dir_entry.path()) else {
                    continue;
                };
                let Ok((canon_child, child_meta)) =
                    resolve_child_in_verified_dir(&self.canon_root, &cur_dir, &name_os, &lmeta)
                else {
                    continue;
                };

                let child_uri = Self::path_to_uri(&canon_child)?;
                entries.push(Self::build_metadata(child_uri, &child_meta, None));

                if recursive
                    && child_meta.is_dir()
                    && depth < MAX_LIST_DEPTH
                    && visited_dirs.insert(canon_child.clone())
                {
                    queue.push((canon_child, depth + 1));
                }
            }
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.uri.as_str().cmp(b.uri.as_str()))
        });

        let canon_uri = Self::path_to_uri(&canon_dir)?;
        Ok(SystemResponse::List {
            uri: canon_uri,
            entries,
        })
    }

    pub fn rename(&self, from: &Uri, to: &Uri) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(from)?;
        Self::ensure_file_uri(to)?;
        let from_canon =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(from.path()))?;
        if from_canon == self.canon_root {
            return Err(FileServiceError::InvalidTarget(
                "cannot rename workspace root".to_owned(),
            ));
        }

        let to_target =
            resolve_target_within_canon_root(&self.canon_root, Path::new(to.path()))?;
        if to_target == self.canon_root {
            return Err(FileServiceError::InvalidTarget(
                "cannot overwrite workspace root".to_owned(),
            ));
        }

        std::fs::rename(&from_canon, &to_target)?;
        self.revision_cache.invalidate(&from_canon);
        self.revision_cache.invalidate(&to_target);

        let from_uri = Self::path_to_uri(&from_canon)?;
        let to_uri = Self::path_to_uri(&to_target)?;
        Ok(SystemResponse::RenameOk {
            from: from_uri,
            to: to_uri,
        })
    }

    pub fn remove(&self, uri: &Uri) -> Result<SystemResponse, FileServiceError> {
        Self::ensure_file_uri(uri)?;
        let target =
            resolve_candidate_within_canon_root(&self.canon_root, Path::new(uri.path()))?;
        if target == self.canon_root {
            return Err(FileServiceError::InvalidTarget(
                "cannot remove workspace root".to_owned(),
            ));
        }

        let meta = std::fs::metadata(&target)?;
        if meta.is_dir() {
            std::fs::remove_dir(&target)?;
        } else {
            std::fs::remove_file(&target)?;
        }
        self.revision_cache.invalidate(&target);

        let canon_uri = Self::path_to_uri(&target)?;
        Ok(SystemResponse::RemoveOk { uri: canon_uri })
    }
}

enum AtomicWriteError {
    AlreadyExists,
    Io(io::Error),
}

impl From<io::Error> for AtomicWriteError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

fn write_atomic_temp(
    parent_dir: &Path,
    target: &Path,
    bytes: &[u8],
    preserve_permissions: Option<std::fs::Permissions>,
    noclobber: bool,
) -> Result<(), AtomicWriteError> {
    let mut tmp = NamedTempFile::new_in(parent_dir)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    if let Some(perms) = preserve_permissions {
        tmp.as_file().set_permissions(perms)?;
    }

    if noclobber {
        tmp.persist_noclobber(target).map_err(|err| {
            if err.error.kind() == io::ErrorKind::AlreadyExists {
                AtomicWriteError::AlreadyExists
            } else {
                AtomicWriteError::Io(err.error)
            }
        })?;
    } else {
        tmp.persist(target).map_err(|err| AtomicWriteError::Io(err.error))?;
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

fn compute_base_revision_streaming(path: &Path) -> Result<BaseRevision, io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total_len: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
            total_len = total_len.saturating_add(n as u64);
        }
    }
    let digest = hasher.finalize();
    Ok(BaseRevision::new(total_len, encode_hex(&digest)))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn revision_cache_skips_hashing_when_mtime_and_len_unchanged() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let svc = FileService::new(dir.path(), 16 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("service: {e}"));
        let file = svc.canon_root().join("cached.txt");
        std::fs::write(&file, "hello cache\n").unwrap_or_else(|e| panic!("write: {e}"));
        let uri = FileService::path_to_uri(&file).unwrap_or_else(|e| panic!("uri: {e}"));

        let _ = svc.stat(&uri).unwrap_or_else(|e| panic!("stat 1: {e}"));
        assert_eq!(svc.revision_cache.hash_computations(), 1);

        let _ = svc.stat(&uri).unwrap_or_else(|e| panic!("stat 2: {e}"));
        assert_eq!(
            svc.revision_cache.hash_computations(),
            1,
            "second stat with unchanged mtime and byte_len must skip hashing"
        );
    }

    #[test]
    fn read_populates_revision_cache_and_rejects_directory() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let svc = FileService::new(dir.path(), 16 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("service: {e}"));
        let file = svc.canon_root().join("readme.txt");
        std::fs::write(&file, "hello fd metadata\n").unwrap_or_else(|e| panic!("write: {e}"));
        let uri = FileService::path_to_uri(&file).unwrap_or_else(|e| panic!("uri: {e}"));

        let resp = svc.read(&uri).unwrap_or_else(|e| panic!("read: {e}"));
        match resp {
            SystemResponse::Read {
                content,
                base_revision,
                metadata,
                ..
            } => {
                assert_eq!(content, "hello fd metadata\n");
                assert_eq!(base_revision.byte_len, 18);
                assert_eq!(metadata.byte_len, 18);
            }
            other => panic!("expected Read, got {other:?}"),
        }
        assert_eq!(svc.revision_cache.hash_computations(), 1);

        let _ = svc.stat(&uri).unwrap_or_else(|e| panic!("stat after read: {e}"));
        assert_eq!(
            svc.revision_cache.hash_computations(),
            1,
            "stat after read must hit revision cache populated from fd metadata"
        );

        let sub = svc.canon_root().join("subdir");
        std::fs::create_dir(&sub).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let sub_uri = FileService::path_to_uri(&sub).unwrap_or_else(|e| panic!("sub uri: {e}"));
        assert!(matches!(svc.read(&sub_uri), Err(FileServiceError::IsDirectory)));
    }

    #[test]
    fn write_cas_concurrent_updates_serialize_and_produce_one_conflict() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let svc = FileService::new(dir.path(), 16 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("service: {e}"));
        let file = svc.canon_root().join("race.txt");
        let uri = FileService::path_to_uri(&file).unwrap_or_else(|e| panic!("uri: {e}"));

        let initial_rev = match svc
            .write_cas(&uri, None, "initial\n")
            .unwrap_or_else(|e| panic!("initial write: {e}"))
        {
            SystemResponse::WriteCasOk { base_revision, .. } => base_revision,
            other => panic!("expected WriteCasOk, got {other:?}"),
        };

        const WORKERS: usize = 8;
        let barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let results: Vec<SystemResponse> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(WORKERS);
            for i in 0..WORKERS {
                let svc_ref = &svc;
                let uri_ref = &uri;
                let rev_clone = initial_rev.clone();
                let bar = Arc::clone(&barrier);
                handles.push(scope.spawn(move || {
                    bar.wait();
                    svc_ref
                        .write_cas(uri_ref, Some(rev_clone), &format!("winner-{i}\n"))
                        .unwrap_or_else(|e| panic!("worker {i} write_cas: {e}"))
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| panic!("worker panicked")))
                .collect()
        });

        let mut ok_count = 0usize;
        let mut conflict_count = 0usize;
        let mut winning_rev = None;
        for res in results {
            match res {
                SystemResponse::WriteCasOk { base_revision, .. } => {
                    ok_count += 1;
                    winning_rev = Some(base_revision);
                }
                SystemResponse::WriteCasConflict(info) => {
                    conflict_count += 1;
                    assert!(info.exists);
                    assert_eq!(info.expected_base.as_ref(), Some(&initial_rev));
                }
                other => panic!("unexpected response: {other:?}"),
            }
        }

        assert_eq!(ok_count, 1, "exactly one concurrent update must succeed");
        assert_eq!(conflict_count, WORKERS - 1);
        assert_eq!(
            svc.write_locks.len(),
            0,
            "per-path lock table must clean up after writes complete"
        );
        let winning_rev = winning_rev.unwrap_or_else(|| panic!("expected winning_rev"));
        let disk_read = svc.read(&uri).unwrap_or_else(|e| panic!("read: {e}"));
        match disk_read {
            SystemResponse::Read { base_revision, .. } => assert_eq!(base_revision, winning_rev),
            other => panic!("expected Read, got {other:?}"),
        }
    }

    #[test]
    fn write_cas_concurrent_creates_serialize_and_produce_one_conflict() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let svc = FileService::new(dir.path(), 16 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("service: {e}"));
        let file = svc.canon_root().join("new_race.txt");
        let uri = FileService::path_to_uri(&file).unwrap_or_else(|e| panic!("uri: {e}"));

        const WORKERS: usize = 6;
        let barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let results: Vec<SystemResponse> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(WORKERS);
            for i in 0..WORKERS {
                let svc_ref = &svc;
                let uri_ref = &uri;
                let bar = Arc::clone(&barrier);
                handles.push(scope.spawn(move || {
                    bar.wait();
                    svc_ref
                        .write_cas(uri_ref, None, &format!("created-{i}\n"))
                        .unwrap_or_else(|e| panic!("worker {i} create: {e}"))
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| panic!("worker panicked")))
                .collect()
        });

        let mut ok_count = 0usize;
        let mut conflict_count = 0usize;
        for res in results {
            match res {
                SystemResponse::WriteCasOk { .. } => ok_count += 1,
                SystemResponse::WriteCasConflict(info) => {
                    conflict_count += 1;
                    assert!(info.exists);
                    assert_eq!(info.expected_base, None);
                    assert!(info.current_base.is_some());
                }
                other => panic!("unexpected response: {other:?}"),
            }
        }
        assert_eq!(ok_count, 1);
        assert_eq!(conflict_count, WORKERS - 1);
        assert_eq!(
            svc.write_locks.len(),
            0,
            "per-path lock table must clean up after creates complete"
        );
    }
}
