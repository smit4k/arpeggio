//! Timed lyrics and deterministic RGBA lyric frames.

mod formats;
mod lrc;
mod playback;
mod renderer;
mod theme;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use formats::{LyricFormat, ParseLyricsError};
pub use lrc::{Cue, Diagnostic, Lyric, LyricError, Syllable, Timeline};
pub use renderer::{CueBounds, Frame, Layout, RenderError, Renderer, Viewport};
pub use theme::{Easing, Theme};
