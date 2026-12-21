use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Errors produced when validating and resolving filesystem paths against a workspace root.
#[derive(Debug)]
pub enum PathGuardError {
    InvalidPath,
    Traversal,
    OutsideRoot,
    NotFound,
    NotRegularFile,
    Io(io::Error),
}

impl fmt::Display for PathGuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => write!(f, "path must not contain NUL bytes or invalid components"),
            Self::Traversal => write!(f, "path traversal (`..`) outside root is not allowed"),
            Self::OutsideRoot => write!(f, "path resolves outside allowed root"),
            Self::NotFound => write!(f, "path not found"),
            Self::NotRegularFile => write!(f, "path is not a regular file"),
            Self::Io(err) => write!(f, "path resolution failed: {err}"),
        }
    }
}

impl std::error::Error for PathGuardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

fn map_canonicalize_err(err: io::Error) -> PathGuardError {
    if err.kind() == io::ErrorKind::NotFound {
        PathGuardError::NotFound
    } else {
        PathGuardError::Io(err)
    }
}

fn ensure_safe_components(path: &Path, allow_absolute: bool) -> Result<PathBuf, PathGuardError> {
    if path.to_string_lossy().contains('\0') {
        return Err(PathGuardError::InvalidPath);
    }

    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                if !allow_absolute {
                    return Err(PathGuardError::OutsideRoot);
                }
                clean.push(comp.as_os_str());
            }
            Component::ParentDir => return Err(PathGuardError::Traversal),
            Component::CurDir => {
                if allow_absolute && clean.as_os_str().is_empty() {
                    clean.push(".");
                }
            }
            Component::Normal(seg) => clean.push(seg),
        }
    }

    Ok(clean)
}

fn reconstruct_from_existing_ancestor(
    canon_base: &Path,
    clean_target: &Path,
) -> Option<PathBuf> {
    let mut tail_rev: Vec<&OsStr> = Vec::new();
    let mut cur = clean_target;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail_rev.push(name);
        }
        cur = parent;
        if let Ok(canon_anc) = std::fs::canonicalize(cur) {
            let mut reconstructed = canon_anc;
            for seg in tail_rev.iter().rev() {
                reconstructed.push(seg);
            }
            if reconstructed.starts_with(canon_base) {
                return Some(reconstructed);
            }
            return None;
        }
    }
    None
}

fn is_ancestor_within_base(canon_base: &Path, clean_target: &Path) -> bool {
    reconstruct_from_existing_ancestor(canon_base, clean_target).is_some()
}

fn canonicalize_within_base(
    canon_base: &Path,
    clean_target: &Path,
) -> Result<PathBuf, PathGuardError> {
    match std::fs::canonicalize(clean_target) {
        Ok(canon_target) => {
            if !canon_target.starts_with(canon_base) {
                return Err(PathGuardError::OutsideRoot);
            }
            Ok(canon_target)
        }
        Err(err) => {
            // Avoid leaking filesystem existence for paths outside `canon_base`.
            if !is_ancestor_within_base(canon_base, clean_target) {
                return Err(PathGuardError::OutsideRoot);
            }
            Err(map_canonicalize_err(err))
        }
    }
}

/// Canonicalizes a workspace root directory once for repeated containment checks.
pub fn canonicalize_root(base: &Path) -> Result<PathBuf, PathGuardError> {
    std::fs::canonicalize(base).map_err(map_canonicalize_err)
}

/// Resolves `rel` against an already-canonicalized `canon_base` without re-canonicalizing `base`.
pub fn resolve_within_canon_root(canon_base: &Path, rel: &Path) -> Result<PathBuf, PathGuardError> {
    let clean_rel = ensure_safe_components(rel, false)?;
    if clean_rel.as_os_str().is_empty() {
        return Ok(canon_base.to_path_buf());
    }
    let joined = canon_base.join(&clean_rel);
    canonicalize_within_base(canon_base, &joined)
}

/// Single source of truth for workspace-root containment.
///
/// Rejects NUL bytes, absolute `rel` paths, lexical `..` traversal, and symlinks that escape
/// `base`, returning the canonicalized path inside `canonicalize(base)`.
pub fn resolve_within_root(base: &Path, rel: &Path) -> Result<PathBuf, PathGuardError> {
    let canon_base = canonicalize_root(base)?;
    resolve_within_canon_root(&canon_base, rel)
}

/// Resolves a candidate path (relative or absolute) against an already-canonicalized `canon_base`.
pub fn resolve_candidate_within_canon_root(
    canon_base: &Path,
    candidate: &Path,
) -> Result<PathBuf, PathGuardError> {
    if candidate.as_os_str().is_empty() {
        return Err(PathGuardError::InvalidPath);
    }
    if candidate.is_relative() {
        return resolve_within_canon_root(canon_base, candidate);
    }

    let clean_abs = ensure_safe_components(candidate, true)?;
    canonicalize_within_base(canon_base, &clean_abs)
}

/// Resolves a candidate path that may be either relative to `base` or already absolute inside
/// `base`, always enforcing `resolve_within_root` containment semantics.
pub fn resolve_candidate_within_root(
    base: &Path,
    candidate: &Path,
) -> Result<PathBuf, PathGuardError> {
    if candidate.as_os_str().is_empty() {
        return Err(PathGuardError::InvalidPath);
    }
    let canon_base = canonicalize_root(base)?;
    resolve_candidate_within_canon_root(&canon_base, candidate)
}

/// Resolves a target path for `write_cas` creation or `rename` destination where the leaf
/// file does not yet exist, while still rejecting escaping symlinks and traversal.
pub fn resolve_target_within_canon_root(
    canon_base: &Path,
    candidate: &Path,
) -> Result<PathBuf, PathGuardError> {
    if candidate.as_os_str().is_empty() {
        return Err(PathGuardError::InvalidPath);
    }
    let clean = if candidate.is_relative() {
        let clean_rel = ensure_safe_components(candidate, false)?;
        if clean_rel.as_os_str().is_empty() {
            return Ok(canon_base.to_path_buf());
        }
        canon_base.join(clean_rel)
    } else {
        ensure_safe_components(candidate, true)?
    };

    if let Ok(canon_target) = std::fs::canonicalize(&clean) {
        if !canon_target.starts_with(canon_base) {
            return Err(PathGuardError::OutsideRoot);
        }
        return Ok(canon_target);
    }

    // If the leaf itself is a dangling symlink, ensure it does not point outside `canon_base`.
    if let Ok(lmeta) = std::fs::symlink_metadata(&clean)
        && lmeta.file_type().is_symlink()
    {
        if let Ok(link_target) = std::fs::read_link(&clean) {
            let joined_link = if link_target.is_absolute() {
                link_target
            } else if let Some(parent) = clean.parent() {
                parent.join(link_target)
            } else {
                return Err(PathGuardError::OutsideRoot);
            };
            if let Ok(clean_link) = ensure_safe_components(&joined_link, true)
                && is_ancestor_within_base(canon_base, &clean_link)
            {
                return Err(PathGuardError::NotFound);
            }
        }
        return Err(PathGuardError::OutsideRoot);
    }

    if let (Some(parent), Some(file_name)) = (clean.parent(), clean.file_name()) {
        let canon_parent = canonicalize_within_base(canon_base, parent)?;
        return Ok(canon_parent.join(file_name));
    }

    if !is_ancestor_within_base(canon_base, &clean) {
        return Err(PathGuardError::OutsideRoot);
    }
    Err(PathGuardError::InvalidPath)
}

/// Resolves a target path against `base`, allowing a nonexistent leaf when its parent exists inside `base`.
pub fn resolve_target_within_root(
    base: &Path,
    candidate: &Path,
) -> Result<PathBuf, PathGuardError> {
    let canon_base = canonicalize_root(base)?;
    resolve_target_within_canon_root(&canon_base, candidate)
}

/// Resolves a path that may already have been deleted (e.g. a `notify` removal event where both
/// the file and its parent directory were removed) by verifying its deepest existing ancestor
/// lies inside `canon_base`.
pub fn resolve_removed_within_canon_root(
    canon_base: &Path,
    candidate: &Path,
) -> Result<PathBuf, PathGuardError> {
    if candidate.as_os_str().is_empty() {
        return Err(PathGuardError::InvalidPath);
    }
    let clean = if candidate.is_relative() {
        let clean_rel = ensure_safe_components(candidate, false)?;
        if clean_rel.as_os_str().is_empty() {
            return Ok(canon_base.to_path_buf());
        }
        canon_base.join(clean_rel)
    } else {
        ensure_safe_components(candidate, true)?
    };

    if let Ok(canon_target) = std::fs::canonicalize(&clean) {
        if canon_target.starts_with(canon_base) {
            return Ok(canon_target);
        }
        return Err(PathGuardError::OutsideRoot);
    }

    reconstruct_from_existing_ancestor(canon_base, &clean).ok_or(PathGuardError::OutsideRoot)
}

/// Resolves a direct child `name` inside `verified_canon_parent` (which must already be canonical
/// and contained in `canon_base`) using its `lstat` metadata (`lmeta`).
///
/// Non-symlink entries avoid `canonicalize()` syscalls while symlinks are strictly canonicalized
/// against `canon_base` to prevent symlink escapes.
pub fn resolve_child_in_verified_dir(
    canon_base: &Path,
    verified_canon_parent: &Path,
    name: &OsStr,
    lmeta: &std::fs::Metadata,
) -> Result<(PathBuf, std::fs::Metadata), PathGuardError> {
    if !verified_canon_parent.starts_with(canon_base) {
        return Err(PathGuardError::OutsideRoot);
    }
    let name_lossy = name.to_string_lossy();
    if name.is_empty()
        || name_lossy.contains('\0')
        || name_lossy.chars().any(std::path::is_separator)
    {
        return Err(PathGuardError::InvalidPath);
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        (Some(Component::ParentDir), _) => return Err(PathGuardError::Traversal),
        _ => return Err(PathGuardError::InvalidPath),
    }

    let child_path = verified_canon_parent.join(name);
    if lmeta.file_type().is_symlink() {
        let canon_child = canonicalize_within_base(canon_base, &child_path)?;
        let target_meta = std::fs::metadata(&canon_child).map_err(map_canonicalize_err)?;
        Ok((canon_child, target_meta))
    } else {
        Ok((child_path, lmeta.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolve_within_root_allows_nested_paths_and_rejects_traversal_and_absolute() {
        let root = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let nested = root.path().join("assets").join("diagrams");
        std::fs::create_dir_all(&nested).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let file = nested.join("arch.png");
        std::fs::write(&file, b"png").unwrap_or_else(|e| panic!("write: {e}"));

        let resolved = resolve_within_root(root.path(), Path::new("assets/diagrams/arch.png"))
            .unwrap_or_else(|e| panic!("valid nested path: {e}"));
        assert_eq!(
            resolved,
            std::fs::canonicalize(&file).unwrap_or_else(|e| panic!("canon: {e}"))
        );

        let root_dot = resolve_within_root(root.path(), Path::new("."))
            .unwrap_or_else(|e| panic!("dot resolves to root: {e}"));
        assert_eq!(
            root_dot,
            std::fs::canonicalize(root.path()).unwrap_or_else(|e| panic!("canon root: {e}"))
        );

        assert!(matches!(
            resolve_within_root(root.path(), Path::new("../secret.png")),
            Err(PathGuardError::Traversal)
        ));
        assert!(matches!(
            resolve_within_root(root.path(), Path::new("assets/../../etc/passwd")),
            Err(PathGuardError::Traversal)
        ));
        assert!(matches!(
            resolve_within_root(root.path(), Path::new("/etc/passwd")),
            Err(PathGuardError::OutsideRoot)
        ));
        assert!(matches!(
            resolve_within_root(root.path(), Path::new("bad\0.png")),
            Err(PathGuardError::InvalidPath)
        ));
        assert!(matches!(
            resolve_within_root(root.path(), Path::new("assets/missing.png")),
            Err(PathGuardError::NotFound)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_target_within_canon_root_handles_new_files_and_rejects_escapes() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let outside = TempDir::new().unwrap_or_else(|e| panic!("outside: {e}"));
        let canon_root =
            canonicalize_root(root.path()).unwrap_or_else(|e| panic!("canon root: {e}"));

        let new_file = resolve_target_within_canon_root(&canon_root, Path::new("new_doc.txt"))
            .unwrap_or_else(|e| panic!("new file target: {e}"));
        assert_eq!(new_file, canon_root.join("new_doc.txt"));

        symlink(outside.path(), canon_root.join("escape_dir"))
            .unwrap_or_else(|e| panic!("symlink escape_dir: {e}"));
        assert!(matches!(
            resolve_target_within_canon_root(&canon_root, Path::new("escape_dir/new.txt")),
            Err(PathGuardError::OutsideRoot)
        ));

        symlink(outside.path().join("nope.txt"), canon_root.join("dangling_out"))
            .unwrap_or_else(|e| panic!("symlink dangling_out: {e}"));
        assert!(matches!(
            resolve_target_within_canon_root(&canon_root, Path::new("dangling_out")),
            Err(PathGuardError::OutsideRoot)
        ));

        assert!(matches!(
            resolve_target_within_canon_root(&canon_root, Path::new("missing_dir/new.txt")),
            Err(PathGuardError::NotFound)
        ));
    }
}
