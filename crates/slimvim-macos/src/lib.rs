#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

//! Native macOS `winit` + `wgpu` (Metal) tracer bullet frontend for `slimvim`.

pub mod app;
pub mod cli;
pub mod clipboard;
pub mod fonts;
pub mod input;
pub mod renderer;
pub mod session;

pub use app::NativeApp;
pub use cli::{CliArgs, LaunchMode, LaunchTarget, parse_args_from};
pub use clipboard::{ClipboardAdapter, MemoryClipboard, SystemClipboard};
pub use fonts::{LoadedFonts, load_fonts};
pub use input::{ime_to_intent, map_key_to_chord, mouse_to_intent, mouse_wheel_to_lines, winit_key_to_chord};
pub use renderer::{OffscreenTargetError, WgpuRenderer};
pub use session::{EditorSession, SaveOutcome, SessionError};
