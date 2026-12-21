#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Browser-free GPU instance buffer packing, glyph atlas management,
//! text shaping, and procedural primitive emission for `slimvim`.

pub mod atlas;
pub mod frame;
pub mod primitives;
pub mod shaper;

use thiserror::Error;

/// Errors returned by `slimvim-render` when initializing fonts or rendering frames.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RenderError {
    #[error("primary font bytes are empty or invalid")]
    InvalidPrimaryFont,
    #[error("fallback font bytes are empty or invalid")]
    InvalidFallbackFont,
    #[error("bold font bytes are empty or invalid")]
    InvalidBoldFont,
    #[error("italic font bytes are empty or invalid")]
    InvalidItalicFont,
}
