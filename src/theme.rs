use serde::{Deserialize, Serialize};

/// Shared theme settings. Omitted JSON fields use the built-in preset.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    /// Font family name. Inter Variable is bundled and other fonts can be supplied to the renderer.
    pub font: String,
    /// Font size in pixels at a viewport height of 1080.
    pub text_size: f32,
    /// Baseline spacing as a multiple of the text size.
    pub line_spacing: f32,
    pub active_color: String,
    pub inactive_color: String,
    pub background: String,
    /// Fraction of the viewport height at which the active group settles.
    pub focus_position: f32,
    /// Transition duration in milliseconds. Set to zero for instant scrolling.
    pub scroll_duration_ms: u32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            font: "Inter Variable".into(),
            text_size: 72.0,
            line_spacing: 1.28,
            active_color: "#f7f0e0".into(),
            inactive_color: "#76716a".into(),
            background: "#191815".into(),
            focus_position: 0.4,
            scroll_duration_ms: 250,
        }
    }
}
