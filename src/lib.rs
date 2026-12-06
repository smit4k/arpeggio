//! Timed LRC cues and deterministic, opaque RGBA lyric frames.

mod lrc;
mod renderer;
mod theme;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use lrc::{Cue, Diagnostic, Syllable, Timeline};
pub use renderer::{CueBounds, Frame, RenderError, Renderer, Viewport};
pub use theme::Theme;
