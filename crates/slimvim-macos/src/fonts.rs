use std::path::{Path, PathBuf};

use thiserror::Error;

const PRIMARY_FONT_FILE: &str = "JetBrainsMono-Regular.ttf";
const FALLBACK_FONT_FILE: &str = "SymbolsNerdFontMono-Regular.ttf";

#[derive(Debug, Clone)]
pub struct LoadedFonts {
    pub primary: Vec<u8>,
    pub fallback: Option<Vec<u8>>,
    pub primary_path: PathBuf,
    pub fallback_path: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum FontLoadError {
    #[error("unable to locate a primary monospace font (checked overrides and asset directories)")]
    PrimaryNotFound,
    #[error("failed to read font '{path}': {source}")]
    ReadFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Load primary and optional fallback font bytes from disk at runtime (never embedded via `include_bytes!`).
pub fn load_fonts(
    primary_override: Option<&Path>,
    fallback_override: Option<&Path>,
) -> Result<LoadedFonts, FontLoadError> {
    let primary_env = std::env::var_os("SLIMVIM_FONT_PATH").map(PathBuf::from);
    let primary_path = if let Some(path) = primary_override {
        path.to_path_buf()
    } else if let Some(path) = primary_env {
        path
    } else {
        locate_primary_font().ok_or(FontLoadError::PrimaryNotFound)?
    };

    let primary = std::fs::read(&primary_path).map_err(|source| FontLoadError::ReadFailed {
        path: primary_path.clone(),
        source,
    })?;

    let fallback_env = std::env::var_os("SLIMVIM_FALLBACK_FONT_PATH").map(PathBuf::from);
    let fallback_candidate = if let Some(path) = fallback_override {
        Some(path.to_path_buf())
    } else if let Some(path) = fallback_env {
        Some(path)
    } else {
        locate_asset_font(FALLBACK_FONT_FILE)
    };

    let (fallback, fallback_path) = match fallback_candidate {
        Some(path) => match std::fs::read(&path) {
            Ok(bytes) => (Some(bytes), Some(path)),
            Err(source) if fallback_override.is_some() => {
                return Err(FontLoadError::ReadFailed { path, source });
            }
            Err(_) => (None, None),
        },
        None => (None, None),
    };

    Ok(LoadedFonts {
        primary,
        fallback,
        primary_path,
        fallback_path,
    })
}

fn locate_primary_font() -> Option<PathBuf> {
    if let Some(found) = locate_asset_font(PRIMARY_FONT_FILE) {
        return Some(found);
    }

    let system_candidates = [
        "/System/Library/Fonts/Supplemental/JetBrainsMono-Regular.ttf",
        "/Library/Fonts/JetBrainsMono-Regular.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/System/Library/Fonts/Monaco.ttf",
        "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    ];
    for candidate in system_candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn locate_asset_font(file_name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("web/public/fonts").join(file_name));
        candidates.push(cwd.join("assets/fonts").join(file_name));
        candidates.push(cwd.join("fonts").join(file_name));
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest_dir.join("../../web/public/fonts").join(file_name));

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join("fonts").join(file_name));
        candidates.push(exe_dir.join("../Resources/fonts").join(file_name));
        candidates.push(exe_dir.join("../../web/public/fonts").join(file_name));
    }

    candidates.into_iter().find(|p| p.is_file())
}
