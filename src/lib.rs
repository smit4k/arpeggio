//! Timed LRC cues and deterministic, opaque RGBA lyric frames.

mod lrc;
mod renderer;
mod theme;

pub use lrc::{Cue, Diagnostic, Syllable, Timeline};
pub use renderer::{Frame, RenderError, Renderer, Viewport};
pub use theme::Theme;
