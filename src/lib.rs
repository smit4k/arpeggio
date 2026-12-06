//! Timed lyrics and deterministic RGBA lyric frames.

mod lrc;
mod renderer;
mod theme;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use lrc::{Cue, Diagnostic, Lyric, LyricError, Syllable, Timeline};
pub use renderer::{CueBounds, Frame, Layout, RenderError, Renderer, Viewport};
pub use theme::{Easing, Theme};
