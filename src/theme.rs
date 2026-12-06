use serde::{Deserialize, Serialize};

/// Easing applied to the upward motion of a syllable lift.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    Linear,
    EaseInOut,
    #[default]
    EaseOut,
}

impl Easing {
    pub(crate) fn sample(self, t: f32) -> f32 {
        match self {
            Self::Linear => t,
            Self::EaseInOut => t * t * (3.0 - 2.0 * t),
            Self::EaseOut if t == 0.0 || t == 1.0 => t,
            Self::EaseOut => {
                // CSS ease-out is cubic-bezier(0, 0, 0.58, 1). Solve its x coordinate first.
                let (mut low, mut high) = (0.0, 1.0);
                for _ in 0..12 {
                    let u = (low + high) * 0.5;
                    if u * u * (1.74 * (1.0 - u) + u) < t {
                        low = u;
                    } else {
                        high = u;
                    }
                }
                let u = (low + high) * 0.5;
                u * u * (3.0 - 2.0 * u)
            }
        }
    }
}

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
    /// Extra milliseconds per cue of distance from the scroll target.
    pub scroll_duration_per_line_ms: u32,
    pub disable_richsync: bool,
    /// Explicitly show or hide credits. Omission preserves the original view.
    pub hide_credits: Option<bool>,
    pub long_word_threshold_ms: Option<u32>,
    pub long_word_wrap_threshold: Option<u32>,
    pub line_synced_animation_delay_ms: Option<u32>,
    pub swipe_lead_ratio: f64,
    pub swipe_duration_ratio: f64,
    pub lyric_ending_threshold_s: f64,
    pub early_scroll_consider_s: f64,
    pub passive_scroll_enabled: Option<bool>,
    pub passive_scroll_seconds_per_line: Option<f64>,
    /// Lift in pixels at the default text size of 72. Scales with text size and viewport height.
    /// Set to zero to disable the lift.
    pub syllable_lift_px: f32,
    /// Minimum rise time in milliseconds. Longer syllables rise for their full duration.
    /// Zero disables the lift.
    pub syllable_lift_duration_ms: u32,
    pub syllable_lift_easing: Easing,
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
            scroll_duration_per_line_ms: 0,
            disable_richsync: false,
            hide_credits: None,
            long_word_threshold_ms: None,
            long_word_wrap_threshold: None,
            line_synced_animation_delay_ms: None,
            swipe_lead_ratio: 0.0,
            swipe_duration_ratio: 1.0,
            lyric_ending_threshold_s: 0.0,
            early_scroll_consider_s: 0.0,
            passive_scroll_enabled: None,
            passive_scroll_seconds_per_line: None,
            syllable_lift_px: 3.6,
            syllable_lift_duration_ms: 1000,
            syllable_lift_easing: Easing::default(),
        }
    }
}

impl Theme {
    /// The configured time spent per untimed line, in milliseconds.
    pub fn passive_scroll_ms(&self) -> Option<f64> {
        self.passive_scroll_enabled
            .unwrap_or(self.passive_scroll_seconds_per_line.is_some())
            .then(|| self.passive_scroll_seconds_per_line.unwrap_or(3.5) * 1_000.0)
    }
}
