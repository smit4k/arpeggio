use std::time::Duration;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FeatureTag, FontFeatures, FontSystem, LineIter, Metrics,
    PhysicalGlyph, Shaping, SubpixelBin, SwashCache, SwashContent, SwashImage, Weight, Wrap,
    fontdb,
};
use thiserror::Error;

use crate::{Easing, Theme, Timeline, lrc::LYRIC_TAIL_MS};

const DEFAULT_HIGHLIGHT_MS: i64 = 330;

/// The scrolling lyric view or a transparent overlay containing only the active cue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    #[default]
    Scroll,
    Stage,
}

#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// The visible part of a lyric group in the most recently rendered frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CueBounds {
    pub cue: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub struct Frame<'a> {
    pub viewport: Viewport,
    /// Row-major RGBA bytes with straight alpha.
    pub rgba: &'a [u8],
    /// Index into `Timeline::cues()`, or `None` during an instrumental break.
    pub active_cue: Option<usize>,
    /// Whether this call redrew the pixel buffer.
    pub redrawn: bool,
}

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("viewport width and height must be in 1..=8192")]
    Viewport,
    #[error("invalid theme field: {0}")]
    Theme(&'static str),
    #[error("could not load a supplied font")]
    InvalidFont,
    #[error("font family {0:?} is unavailable")]
    MissingFont(String),
}

/// Lays out lyrics once for a viewport and theme, then reuses its RGBA buffer across frames.
pub struct Renderer {
    viewport: Viewport,
    layout: Layout,
    pixels: Vec<[u8; 4]>,
    fonts: FontSystem,
    glyph_cache: SwashCache,
    rows: Vec<Row>,
    cues: Vec<Keyframe>,
    scrolls: Vec<ScrollMotion>,
    scroll_durations: Vec<f64>,
    max_scroll_ms: f64,
    passive_scroll_ms: Option<f64>,
    unsynced: bool,
    credits: Option<usize>,
    motion_windows: Vec<(i64, i64)>,
    colors: [Color; 3],
    focus: f32,
    line_height: f32,
    scroll_duration_ms: f64,
    lift_distance: f64,
    lift_easing: Easing,
    last_frame: Option<Scene>,
}

struct Row {
    cue: usize,
    top: f32,
    glyphs: Vec<Glyph>,
}

struct Glyph {
    physical: PhysicalGlyph,
    offset_ms: i64,
    lift_duration_ms: i64,
    sweep: Option<GlyphSweep>,
    glow_ms: i64,
    letter_glow: bool,
}

#[derive(Clone, Copy, Default)]
struct SpanMotion {
    lift_ms: i64,
    highlight_ms: i64,
    lead_ms: i64,
    whole_span: bool,
    glow_ms: i64,
    letter_glow: bool,
    first_char: usize,
    last_char: usize,
}

struct GlyphSweep {
    duration_ms: i64,
    lead_ms: i64,
    whole_span: bool,
    span_chars: f32,
    first_char: f32,
    cluster_chars: f32,
    x: f32,
    advance: f32,
}

struct Keyframe {
    time_ms: i64,
    end_ms: Option<i64>,
    active: bool,
    top: f32,
    bottom: f32,
    width: f32,
    syllable_offsets: Vec<i64>,
    target: f64,
}

struct ScrollMotion {
    time_ms: i64,
    duration_ms: f64,
    start: f64,
    target: f64,
    target_cue: usize,
    slope: f64,
}

impl Keyframe {
    fn active_at(&self, time_ms: f64) -> bool {
        self.active && self.end_ms.is_none_or(|end| time_ms < end as f64)
    }

    fn next_syllable(&self, elapsed: f64) -> usize {
        self.syllable_offsets
            .partition_point(|&offset| offset as f64 <= elapsed)
    }
}

impl ScrollMotion {
    fn new(
        time_ms: i64,
        duration_ms: f64,
        target_cue: usize,
        target: f64,
        start: f64,
        speed: f64,
    ) -> Self {
        let max_slope = 3.0 * (target - start).max(0.0);
        // Carry momentum through rapid cues without overshooting the new target.
        let slope = if speed > 0.0 {
            (speed * duration_ms).min(max_slope)
        } else {
            max_slope
        };
        Self {
            time_ms,
            duration_ms,
            start,
            target,
            target_cue,
            slope,
        }
    }

    fn motion(&self, time_ms: f64) -> (f64, f64) {
        let duration_ms = self.duration_ms;
        let elapsed = time_ms - self.time_ms as f64;
        if elapsed >= duration_ms {
            return (self.target, 0.0);
        }
        let t = elapsed / duration_ms;
        let distance = self.target - self.start;
        let a = 3.0 * distance - 2.0 * self.slope;
        let b = self.slope - 2.0 * distance;
        (
            self.start + t * (self.slope + t * (a + t * b)),
            (self.slope + t * (2.0 * a + t * 3.0 * b)) / duration_ms,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scene {
    active_cue: Option<usize>,
    scroll: f32,
    highlighted_through_ms: i64,
    motion_time_ms: Option<f64>,
    glide: Option<Glide>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Glide {
    first: usize,
    last: usize,
    time_ms: f64,
}

impl Renderer {
    /// Inter Variable is built in. Extra font files are loaded in memory on every platform.
    pub fn new(
        timeline: &Timeline,
        viewport: Viewport,
        theme: &Theme,
        extra_fonts: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<Self, RenderError> {
        Self::new_with_layout(timeline, viewport, theme, extra_fonts, Layout::Scroll)
    }

    /// Lays out lyrics for the requested view without changing the input timeline.
    pub fn new_with_layout(
        timeline: &Timeline,
        viewport: Viewport,
        theme: &Theme,
        extra_fonts: impl IntoIterator<Item = Vec<u8>>,
        layout: Layout,
    ) -> Result<Self, RenderError> {
        Self::with_scroll_duration(timeline, viewport, theme, extra_fonts, layout, None)
    }

    pub(crate) fn with_scroll_duration(
        timeline: &Timeline,
        viewport: Viewport,
        theme: &Theme,
        extra_fonts: impl IntoIterator<Item = Vec<u8>>,
        layout: Layout,
        duration_for_distance: Option<&dyn Fn(usize) -> Option<u32>>,
    ) -> Result<Self, RenderError> {
        if !(1..=8192).contains(&viewport.width) || !(1..=8192).contains(&viewport.height) {
            return Err(RenderError::Viewport);
        }
        for (name, value, range) in [
            ("text_size", theme.text_size, 1.0..=256.0),
            ("line_spacing", theme.line_spacing, 1.0..=4.0),
            ("focus_position", theme.focus_position, 0.0..=1.0),
            ("syllable_lift_px", theme.syllable_lift_px, 0.0..=f32::MAX),
        ] {
            if !range.contains(&value) {
                return Err(RenderError::Theme(name));
            }
        }
        for (field, value, min, max) in [
            ("swipe_lead_ratio", theme.swipe_lead_ratio, 0.0, 1.0),
            (
                "swipe_duration_ratio",
                theme.swipe_duration_ratio,
                0.0,
                f64::MAX,
            ),
            (
                "lyric_ending_threshold_s",
                theme.lyric_ending_threshold_s,
                0.0,
                f64::MAX,
            ),
            (
                "early_scroll_consider_s",
                theme.early_scroll_consider_s,
                0.0,
                f64::MAX,
            ),
            (
                "passive_scroll_seconds_per_line",
                theme.passive_scroll_seconds_per_line.unwrap_or(3.5),
                0.001,
                f64::from(u32::MAX),
            ),
        ] {
            if !(min..=max).contains(&value) {
                return Err(RenderError::Theme(field));
            }
        }
        let colors = [
            color(&theme.background).ok_or(RenderError::Theme("background"))?,
            color(&theme.inactive_color).ok_or(RenderError::Theme("inactive_color"))?,
            color(&theme.active_color).ok_or(RenderError::Theme("active_color"))?,
        ];
        let held_threshold = theme
            .long_word_threshold_ms
            .or(theme.long_word_wrap_threshold.map(|_| 1_500));
        let highlight_enabled = colors[1] != colors[2] || held_threshold.is_some();

        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../fonts/InterVariable.ttf").to_vec());
        for font in extra_fonts {
            let count = db.len();
            db.load_font_data(font);
            if db.len() == count {
                return Err(RenderError::InvalidFont);
            }
        }
        if !db
            .faces()
            .any(|face| face.families.iter().any(|(name, _)| name == &theme.font))
        {
            return Err(RenderError::MissingFont(theme.font.clone()));
        }

        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let width = viewport.width as f32;
        let height = viewport.height as f32;
        let size = (theme.text_size * height / 1080.0).max(1.0);
        let line_height = size * theme.line_spacing;
        let duration = match layout {
            Layout::Scroll => f64::from(theme.scroll_duration_ms),
            Layout::Stage => 0.0,
        };
        let mut buffer = Buffer::new_empty(Metrics::new(size, line_height));
        buffer.set_size(Some(width * 0.8), None);
        buffer.set_wrap(Wrap::WordOrGlyph);
        let attrs = Attrs::new()
            .family(Family::Name(&theme.font))
            .weight(Weight::SEMIBOLD);
        // Keep optional ligatures from joining separately timed syllables.
        let mut features = FontFeatures::new();
        features.disable(FeatureTag::new(b"liga"));
        features.disable(FeatureTag::new(b"clig"));
        let timed_attrs = attrs.clone().font_features(features);

        let mut rows = Vec::new();
        let unsynced = timeline.is_unsynced();
        let lyrics_count = timeline.cues().len();
        let credits = (layout == Layout::Scroll && theme.hide_credits == Some(false))
            .then(|| timeline.credits_label())
            .flatten()
            .map(|label| crate::Cue {
                time_ms: timeline.credits_time_ms(),
                lines: vec![label],
            });
        let mut cues: Vec<Keyframe> =
            Vec::with_capacity(lyrics_count + usize::from(credits.is_some()));
        let min_lift_ms = if theme.syllable_lift_px > 0.0 {
            i64::from(theme.syllable_lift_duration_ms)
        } else {
            0
        };
        let mut motion_windows = Vec::new();
        let mut top = 0.0;
        for (index, cue) in timeline.cues().iter().chain(credits.as_ref()).enumerate() {
            let explicit_end_ms = timeline.end_ms(index);
            let lyric_end_ms = explicit_end_ms
                .into_iter()
                .chain(
                    timeline
                        .cues()
                        .get(index + 1)
                        .or(credits.as_ref().filter(|_| index + 1 == lyrics_count))
                        .map(|next| next.time_ms),
                )
                .min();
            let end_ms = lyric_end_ms.or_else(|| {
                (layout == Layout::Stage)
                    .then(|| timeline.last_lyric_timestamp(index) + LYRIC_TAIL_MS)
            });
            let group_top = top;
            let mut group_width = 0.0_f32;
            let mut syllable_offsets = Vec::new();
            let mut has_lift = false;
            for (line_index, text) in cue.lines.iter().enumerate() {
                let timed_spans = timeline.syllables(index, line_index);
                let force_line = theme.disable_richsync && !timed_spans.is_empty();
                let spans = if force_line { &[] } else { timed_spans };
                let line_attrs = if spans.is_empty() {
                    &attrs
                } else {
                    &timed_attrs
                };
                syllable_offsets.extend(
                    spans
                        .iter()
                        .filter(|span| span.byte_start < text.len())
                        .map(|span| span.offset_ms),
                );
                let mut motions = Vec::new();
                let mut char_bytes = Vec::new();
                let naturally_animated = !unsynced
                    && index < lyrics_count
                    && !force_line
                    && (!spans.is_empty() || text.split_whitespace().take(2).count() == 1);
                let line_fade = (spans.is_empty() && !unsynced && index < lyrics_count)
                    .then_some(theme.line_synced_animation_delay_ms)
                    .flatten();
                if naturally_animated || line_fade.is_some() {
                    if highlight_enabled {
                        char_bytes.extend(text.char_indices().map(|(byte, _)| byte));
                    }
                    for next in 0..=spans.len() {
                        let start = spans[..next].last();
                        let following = spans.get(next);
                        let bytes = start.map_or(0, |span| span.byte_start)
                            ..following.map_or(text.len(), |span| span.byte_start);
                        let start_ms = cue.time_ms + start.map_or(0, |span| span.offset_ms);
                        let span_text = &text[bytes.clone()];
                        let trimmed_start = span_text.trim_start();
                        let visible = trimmed_start.trim_end();
                        if visible.is_empty() || end_ms.is_some_and(|end| start_ms >= end) {
                            motions.push(SpanMotion::default());
                            continue;
                        }
                        let span_end = following
                            .map(|span| cue.time_ms + span.offset_ms)
                            .into_iter()
                            .chain(lyric_end_ms)
                            .min();
                        let span_ms = span_end.map(|end| end - start_ms);
                        let lift_ms = if naturally_animated && min_lift_ms > 0 {
                            span_ms.unwrap_or(0).max(min_lift_ms)
                        } else {
                            0
                        };
                        let mut lead_ms = 0;
                        let highlight_ms = if !highlight_enabled {
                            0
                        } else if let Some(delay) = line_fade {
                            i64::from(delay)
                        } else {
                            let duration = span_ms.unwrap_or(DEFAULT_HIGHLIGHT_MS);
                            if spans.is_empty() && explicit_end_ms.is_none() {
                                // A gap after a line-only cue can include silence after the word.
                                duration.min(DEFAULT_HIGHLIGHT_MS)
                            } else if spans.is_empty() {
                                duration
                            } else {
                                lead_ms = ((duration as f64 * theme.swipe_lead_ratio).round()
                                    as i64)
                                    .min(start_ms - cue.time_ms);
                                if theme.swipe_duration_ratio == 1.0 {
                                    duration
                                } else {
                                    (duration as f64 * theme.swipe_duration_ratio).round() as i64
                                }
                            }
                        };
                        let glow_ms = span_ms
                            .filter(|&ms| {
                                held_threshold.is_some_and(|threshold| ms >= i64::from(threshold))
                            })
                            .unwrap_or(0);
                        let highlight_start = start_ms - lead_ms;
                        let finish = start_ms
                            .saturating_add(lift_ms.max(glow_ms))
                            .max(highlight_start.saturating_add(highlight_ms));
                        if finish > highlight_start {
                            motion_windows.push((
                                highlight_start,
                                end_ms.map_or(finish, |end| end.min(finish)),
                            ));
                        }
                        has_lift |= lift_ms > 0;
                        let first_byte = bytes.start + span_text.len() - trimmed_start.len();
                        motions.push(SpanMotion {
                            lift_ms,
                            highlight_ms,
                            lead_ms,
                            whole_span: line_fade.is_some(),
                            glow_ms,
                            letter_glow: glow_ms > 0
                                && theme
                                    .long_word_wrap_threshold
                                    .is_some_and(|max| visible.chars().count() > max as usize),
                            first_char: char_bytes.partition_point(|&byte| byte < first_byte),
                            last_char: char_bytes
                                .partition_point(|&byte| byte < first_byte + visible.len()),
                        });
                    }
                }
                buffer.set_text(text, line_attrs, Shaping::Advanced, Some(Align::Left));
                buffer.shape_until_scroll(&mut fonts, false);
                let line_starts: Vec<_> = if spans.is_empty() {
                    Vec::new()
                } else {
                    LineIter::new(text).map(|(bytes, _)| bytes.start).collect()
                };
                let mut bottom: f32 = 0.0;
                for line in buffer.layout_runs() {
                    group_width = group_width.max(line.line_w);
                    let line_start = line_starts.get(line.line_i).copied().unwrap_or(0);
                    let glyphs = line
                        .glyphs
                        .iter()
                        .map(|glyph| {
                            let next = spans.partition_point(|span| {
                                span.byte_start <= line_start + glyph.start
                            });
                            let offset_ms =
                                spans[..next].last().map_or(i64::MIN, |span| span.offset_ms);
                            let motion = motions.get(next).copied().unwrap_or_default();
                            let sweep = (motion.highlight_ms > 0).then(|| {
                                let first = char_bytes
                                    .partition_point(|&byte| byte < line_start + glyph.start);
                                let last = char_bytes
                                    .partition_point(|&byte| byte < line_start + glyph.end)
                                    .min(motion.last_char);
                                let x = glyph.x + width * 0.1;
                                let (x, advance) = if glyph.level.is_rtl() {
                                    (x + glyph.w, -glyph.w)
                                } else {
                                    (x, glyph.w)
                                };
                                GlyphSweep {
                                    duration_ms: motion.highlight_ms,
                                    lead_ms: motion.lead_ms,
                                    whole_span: motion.whole_span,
                                    span_chars: (motion.last_char - motion.first_char) as f32,
                                    first_char: first.saturating_sub(motion.first_char) as f32,
                                    cluster_chars: last.saturating_sub(first).max(1) as f32,
                                    x,
                                    advance,
                                }
                            });
                            Glyph {
                                physical: glyph
                                    .physical((width * 0.1, line.line_y - line.line_top), 1.0),
                                offset_ms,
                                lift_duration_ms: motion.lift_ms,
                                sweep,
                                glow_ms: motion.glow_ms,
                                letter_glow: motion.letter_glow,
                            }
                        })
                        .collect();
                    rows.push(Row {
                        cue: index,
                        top: top + line.line_top,
                        glyphs,
                    });
                    bottom = line.line_top + line.line_height;
                }
                top += bottom;
            }
            top = top.max(group_top + line_height);
            let target = f64::from((group_top + top) * 0.5);
            syllable_offsets.sort_unstable();
            syllable_offsets.dedup();
            syllable_offsets.retain(|offset| end_ms.is_none_or(|end| cue.time_ms + offset < end));
            if has_lift
                && layout == Layout::Scroll
                && let Some(end) = end_ms
            {
                motion_windows.push((end, end + i64::from(theme.scroll_duration_ms)));
            }
            cues.push(Keyframe {
                time_ms: cue.time_ms,
                end_ms,
                active: !cue.lines.is_empty(),
                top: group_top,
                bottom: top,
                width: group_width.min(width * 0.8),
                syllable_offsets,
                target,
            });
            top += size * 0.24;
        }
        motion_windows.sort_unstable();
        // A later start can overlap a longer animation that is already in progress.
        let mut latest_end = i64::MIN;
        for (_, end) in &mut motion_windows {
            latest_end = latest_end.max(*end);
            *end = latest_end;
        }
        let scrolls = if layout == Layout::Scroll && !unsynced {
            scroll_motions(&cues, theme, credits.is_some())
        } else {
            Vec::new()
        };
        let scroll_durations: Vec<_> = if !scrolls.is_empty()
            && (duration_for_distance.is_some() || theme.scroll_duration_per_line_ms > 0)
        {
            (0..cues.len())
                .map(|distance| {
                    duration_for_distance
                        .and_then(|resolve| resolve(distance))
                        .map_or_else(
                            || {
                                f64::from(theme.scroll_duration_ms)
                                    + f64::from(theme.scroll_duration_per_line_ms) * distance as f64
                            },
                            f64::from,
                        )
                })
                .collect()
        } else {
            Vec::new()
        };
        let max_scroll_ms = scroll_durations.iter().copied().fold(0.0, f64::max);

        Ok(Self {
            viewport,
            layout,
            pixels: vec![[0; 4]; (viewport.width * viewport.height) as usize],
            fonts,
            glyph_cache: SwashCache::new(),
            rows,
            cues,
            scrolls,
            scroll_durations,
            max_scroll_ms,
            passive_scroll_ms: (layout == Layout::Scroll && unsynced)
                .then(|| theme.passive_scroll_ms())
                .flatten(),
            unsynced,
            credits: credits.map(|_| lyrics_count),
            motion_windows,
            colors,
            focus: height * theme.focus_position,
            line_height,
            scroll_duration_ms: duration,
            lift_distance: f64::from(theme.syllable_lift_px) * f64::from(size) / 72.0,
            lift_easing: theme.syllable_lift_easing,
            last_frame: None,
        })
    }

    /// Returns the frame at an exact playback time, independent of previous calls.
    pub fn frame_at(&mut self, time: Duration) -> Frame<'_> {
        let scene = self.scene_at(time);
        let redrawn = self.last_frame != Some(scene);
        if redrawn {
            self.draw(scene);
            self.last_frame = Some(scene);
        }
        Frame {
            viewport: self.viewport,
            rgba: self.pixels.as_flattened(),
            active_cue: scene.active_cue.filter(|cue| Some(*cue) != self.credits),
            redrawn,
        }
    }

    /// Visible lyric hit areas in viewport pixels. Instrumental breaks have no hit area.
    pub fn visible_cues(&self) -> impl Iterator<Item = CueBounds> + '_ {
        self.last_frame.into_iter().flat_map(move |scene| {
            let (min_scroll, max_scroll) = self.scroll_range(scene);
            let height = self.viewport.height as f32;
            let range = match self.layout {
                Layout::Stage => scene.active_cue.map_or(0..0, |cue| cue..cue + 1),
                Layout::Scroll => {
                    let first_offset = self.focus - min_scroll;
                    let last_offset = self.focus - max_scroll;
                    let first = self
                        .cues
                        .partition_point(|cue| cue.bottom + first_offset <= 0.0);
                    let last = self
                        .cues
                        .partition_point(|cue| cue.top + last_offset < height);
                    first..last
                }
            };
            range.filter_map(move |index| {
                let cue = &self.cues[index];
                let offset = self.focus - self.cue_scroll(scene, index);
                let y = (cue.top + offset).max(0.0);
                let clipped_height = (cue.bottom + offset).min(height) - y;
                (cue.width > 0.0 && clipped_height > 0.0).then_some(CueBounds {
                    cue: index,
                    x: self.viewport.width as f32 * 0.1,
                    y,
                    width: cue.width,
                    height: clipped_height,
                })
            })
        })
    }

    /// Bounds of the most recently painted stage cue in viewport pixels.
    pub fn stage_box(&self) -> Option<CueBounds> {
        (self.layout == Layout::Stage)
            .then(|| self.visible_cues().next())
            .flatten()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn has_credits(&self) -> bool {
        self.credits.is_some()
    }

    /// Returns the current time during animation, or the next timestamp that changes the scene.
    /// Returns `None` when the frame will stay static for the rest of playback.
    pub fn next_update(&self, time: Duration) -> Option<Duration> {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        if self.unsynced {
            return self
                .passive_scroll_ms
                .filter(|ms| time_ms < *ms * self.cues.len().saturating_sub(1) as f64)
                .map(|_| time);
        }
        if self
            .motion_window_end(time_ms)
            .is_some_and(|end| time_ms < end)
        {
            return Some(time);
        }
        let next = self.next_cue(time_ms);
        let mut update_ms = self.cues.get(next).map(|cue| cue.time_ms);
        let scroll = self
            .scrolls
            .partition_point(|scroll| scroll.time_ms as f64 <= time_ms);
        if scroll.checked_sub(1).is_some_and(|i| {
            let motion = &self.scrolls[i];
            if self.scroll_durations.is_empty() {
                motion.start != motion.target
                    && time_ms - (motion.time_ms as f64) < motion.duration_ms
            } else {
                self.glide_at(i, time_ms).is_some()
            }
        }) {
            return Some(time);
        }
        if let Some(motion) = self.scrolls.get(scroll) {
            update_ms = Some(update_ms.map_or(motion.time_ms, |next| next.min(motion.time_ms)));
        }
        if let Some(current) = next.checked_sub(1) {
            let cue = &self.cues[current];
            let elapsed = time_ms - cue.time_ms as f64;
            let next_syllable = cue.next_syllable(elapsed);
            if cue.active_at(time_ms) {
                let syllable = cue
                    .syllable_offsets
                    .get(next_syllable)
                    .map(|offset| cue.time_ms + offset);
                update_ms = [update_ms, cue.end_ms, syllable]
                    .into_iter()
                    .flatten()
                    .min();
            }
        }
        update_ms.map(|ms| Duration::from_millis(ms as u64))
    }

    fn next_cue(&self, time_ms: f64) -> usize {
        self.cues
            .partition_point(|cue| cue.time_ms as f64 <= time_ms)
    }

    fn motion_window_end(&self, time_ms: f64) -> Option<f64> {
        let next = self
            .motion_windows
            .partition_point(|&(start, _)| start as f64 <= time_ms);
        self.motion_windows[..next]
            .last()
            .map(|&(_, end)| end as f64)
    }

    fn glide_at(&self, last: usize, time_ms: f64) -> Option<Glide> {
        if time_ms - self.scrolls[last].time_ms as f64 >= self.max_scroll_ms {
            return None;
        }
        let mut first = last;
        while first > 0
            && ((self.scrolls[first].time_ms - self.scrolls[first - 1].time_ms) as f64)
                < self.max_scroll_ms
        {
            first -= 1;
        }
        (self.glide_start(first) != self.scrolls[last].target).then_some(Glide {
            first,
            last,
            time_ms,
        })
    }

    fn glide_start(&self, first: usize) -> f64 {
        first
            .checked_sub(1)
            .map_or(self.cues[0].target, |i| self.scrolls[i].target)
    }

    fn scroll_range(&self, scene: Scene) -> (f32, f32) {
        (
            scene
                .glide
                .map_or(scene.scroll, |glide| self.glide_start(glide.first) as f32),
            scene.scroll,
        )
    }

    fn cue_scroll(&self, scene: Scene, cue: usize) -> f32 {
        let Some(glide) = scene.glide else {
            return scene.scroll;
        };
        let duration =
            |motion: &ScrollMotion| self.scroll_durations[cue.abs_diff(motion.target_cue)];
        let mut first = glide.last;
        while first > glide.first
            && ((self.scrolls[first].time_ms - self.scrolls[first - 1].time_ms) as f64)
                < duration(&self.scrolls[first - 1])
        {
            first -= 1;
        }
        let (mut position, mut speed) = (self.glide_start(first), 0.0);
        for index in first..=glide.last {
            let motion = &self.scrolls[index];
            let end = if index == glide.last {
                glide.time_ms
            } else {
                self.scrolls[index + 1].time_ms as f64
            };
            (position, speed) = ScrollMotion::new(
                motion.time_ms,
                duration(motion),
                motion.target_cue,
                motion.target,
                position,
                speed,
            )
            .motion(end);
        }
        position as f32
    }

    fn scene_at(&self, time: Duration) -> Scene {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        let next = self.next_cue(time_ms);
        let blank = |scroll, motion_time_ms, glide| Scene {
            active_cue: None,
            scroll,
            highlighted_through_ms: i64::MIN,
            motion_time_ms,
            glide,
        };
        if self.unsynced {
            let last = self.cues.len().saturating_sub(1);
            let position = self
                .passive_scroll_ms
                .map_or(0.0, |ms| (time_ms / ms).min(last as f64));
            let index = position as usize;
            let scroll = self.cues.get(index).map_or(0.0, |cue| {
                let next = self
                    .cues
                    .get(index + 1)
                    .map_or(cue.target, |next| next.target);
                cue.target + (next - cue.target) * position.fract()
            });
            return blank(scroll as f32, None, None);
        }
        let scroll = self
            .scrolls
            .partition_point(|motion| motion.time_ms as f64 <= time_ms);
        let scroll = scroll.checked_sub(1);
        let glide = scroll
            .filter(|_| !self.scroll_durations.is_empty())
            .and_then(|index| self.glide_at(index, time_ms));
        let scroll = scroll.map_or_else(
            || {
                if self.layout == Layout::Scroll {
                    self.cues.first().map_or(0.0, |cue| cue.target)
                } else {
                    0.0
                }
            },
            |index| {
                let motion = &self.scrolls[index];
                if self.scroll_durations.is_empty() {
                    motion.motion(time_ms).0
                } else {
                    motion.target
                }
            },
        ) as f32;
        if next == 0 {
            return blank(scroll, None, glide);
        }
        let cue = &self.cues[next - 1];
        let elapsed = time_ms - cue.time_ms as f64;
        let next_syllable = cue.next_syllable(elapsed);
        let motion_time_ms = self.motion_window_end(time_ms).map(|end| time_ms.min(end));
        if !cue.active_at(time_ms) {
            return blank(scroll, motion_time_ms, glide);
        }
        Scene {
            active_cue: Some(next - 1),
            scroll: if self.layout == Layout::Stage {
                cue.target as f32
            } else {
                scroll
            },
            highlighted_through_ms: cue.syllable_offsets[..next_syllable]
                .last()
                .copied()
                .unwrap_or(i64::MIN),
            motion_time_ms,
            glide,
        }
    }

    fn draw(&mut self, scene: Scene) {
        let [background, inactive, active] = self.colors;
        let stage = self.layout == Layout::Stage;
        self.pixels
            .fill(if stage { [0; 4] } else { background.as_rgba() });
        if stage && scene.active_cue.is_none() {
            return;
        }
        if self.glyph_cache.image_cache.len() > 4096 {
            self.glyph_cache.image_cache.clear();
        }

        let (min_scroll, max_scroll) = self.scroll_range(scene);
        // Leave room for glyphs that extend beyond their layout row.
        let first = self
            .rows
            .partition_point(|row| row.top + 2.0 * self.line_height < -(self.focus - min_scroll));
        let last_top = self.viewport.height as f32 - (self.focus - max_scroll) + self.line_height;
        let last_top = scene.motion_time_ms.map_or(last_top, |time_ms| {
            let cue = self.next_cue(time_ms) - 1;
            last_top.max((last_top + self.lift_distance as f32).min(self.cues[cue].bottom))
        });
        let width = self.viewport.width as usize;
        for row in self.rows[first..]
            .iter()
            .take_while(|row| row.top < last_top)
        {
            let is_active = scene.active_cue == Some(row.cue);
            if stage && !is_active {
                continue;
            }
            let baseline = row.top + (self.focus - self.cue_scroll(scene, row.cue));
            let (base_y, subpixel) = SubpixelBin::new(baseline);
            let cue = &self.cues[row.cue];
            let cue_elapsed = scene.motion_time_ms.map(|time| time - cue.time_ms as f64);
            let lift = scene.motion_time_ms.and_then(|time_ms| {
                let end = cue.end_ms.map_or(time_ms, |end| end as f64);
                let elapsed = time_ms.min(end) - cue.time_ms as f64;
                let remaining = if cue.end_ms.is_some() && time_ms >= end {
                    if time_ms - end >= self.scroll_duration_ms {
                        return None;
                    }
                    let progress = ((time_ms - end) / self.scroll_duration_ms) as f32;
                    1.0 - Easing::EaseInOut.sample(progress)
                } else {
                    1.0
                };
                (elapsed >= 0.0).then_some((elapsed, self.lift_distance * f64::from(remaining)))
            });
            for Glyph {
                physical: glyph,
                offset_ms,
                lift_duration_ms,
                sweep,
                glow_ms,
                letter_glow,
            } in &row.glyphs
            {
                let (ink, swipe, lit) = match (is_active, sweep) {
                    (true, Some(sweep)) => {
                        let elapsed = cue_elapsed.unwrap_or(f64::NEG_INFINITY)
                            - (*offset_ms).max(0) as f64
                            + sweep.lead_ms as f64;
                        let progress = (elapsed / sweep.duration_ms as f64).clamp(0.0, 1.0) as f32;
                        // A one-character feather moves through the shaped glyphs.
                        let front = if sweep.whole_span {
                            progress
                        } else {
                            progress * (sweep.span_chars + 1.0) - sweep.first_char
                        };
                        if progress >= 1.0
                            || (!sweep.whole_span && front >= sweep.cluster_chars + 1.0)
                        {
                            (active, None, 1.0)
                        } else if front > 0.0 {
                            (inactive, Some((sweep, front)), 0.0)
                        } else {
                            (inactive, None, 0.0)
                        }
                    }
                    (true, None) if *offset_ms <= scene.highlighted_through_ms => {
                        (active, None, 1.0)
                    }
                    _ if self.unsynced => (active, None, 1.0),
                    _ => (inactive, None, 0.0),
                };
                let lift_px = if let Some((elapsed, distance)) = lift
                    && *lift_duration_ms > 0
                {
                    let progress = ((elapsed - (*offset_ms).max(0) as f64)
                        / *lift_duration_ms as f64)
                        .clamp(0.0, 1.0) as f32;
                    distance * f64::from(self.lift_easing.sample(progress))
                } else {
                    0.0
                };
                let lifted = f64::from(baseline) - lift_px;
                if lifted < f64::from(-2.0 * self.line_height)
                    || lifted >= f64::from(self.viewport.height as f32 + self.line_height)
                {
                    continue;
                }
                let shift = (lift_px * 256.0).round() as i64;
                let y = base_y - (shift / 256) as i32;
                let fraction = (shift % 256) as u32;
                let mut key = glyph.cache_key;
                key.y_bin = subpixel;
                let swipe = swipe.filter(|_| {
                    self.glyph_cache
                        .get_image(&mut self.fonts, key)
                        .as_ref()
                        .is_some_and(|image| image.content == SwashContent::Mask)
                });
                let glow = if is_active && *glow_ms > 0 {
                    let elapsed =
                        cue_elapsed.unwrap_or(f64::NEG_INFINITY) - (*offset_ms).max(0) as f64;
                    if (0.0..*glow_ms as f64).contains(&elapsed) {
                        (1.0 - elapsed / *glow_ms as f64) * f64::from(active.a()) / 255.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                let ink_opacity = u32::from(ink.a());
                let blend = |dx, dy, src: Color| {
                    let x = (glyph.x + dx) as usize;
                    let y = (y + glyph.y + dy) as usize;
                    if x < width && y < self.viewport.height as usize && src.a() != 0 {
                        let (src, opacity, lit) = if let Some((sweep, front)) = swipe {
                            let local = if sweep.advance == 0.0 {
                                0.0
                            } else {
                                ((x as f32 + 0.5 - sweep.x) / sweep.advance).clamp(0.0, 1.0)
                            };
                            let lit = if sweep.whole_span {
                                front
                            } else {
                                (front - local * sweep.cluster_chars).clamp(0.0, 1.0)
                            };
                            let weight = (lit * 256.0).round() as u32;
                            let from_weight = u32::from(inactive.a()) * (256 - weight);
                            let to_weight = u32::from(active.a()) * weight;
                            let total = from_weight + to_weight;
                            if total == 0 {
                                return;
                            }
                            let mix = |from: u8, to: u8| {
                                ((u32::from(from) * from_weight
                                    + u32::from(to) * to_weight
                                    + total / 2)
                                    / total) as u8
                            };
                            let color = Color::rgba(
                                mix(inactive.r(), active.r()),
                                mix(inactive.g(), active.g()),
                                mix(inactive.b(), active.b()),
                                src.a(),
                            );
                            (color, (total + 128) / 256, lit)
                        } else {
                            (src, ink_opacity, lit)
                        };
                        let alpha = (u32::from(src.a()) * opacity + 127) / 255;
                        if alpha == 0 {
                            return;
                        }
                        if glow > 0.0 {
                            let halo_coverage = if *letter_glow { lit } else { 1.0 };
                            let halo_alpha =
                                (f64::from(src.a()) * glow * f64::from(halo_coverage) * 0.09)
                                    .round() as u32;
                            if halo_alpha > 0 {
                                for yy in y.saturating_sub(1)
                                    ..=(y + 1).min(self.viewport.height as usize - 1)
                                {
                                    for xx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                                        if xx != x || yy != y {
                                            blend_over(
                                                &mut self.pixels[yy * width + xx],
                                                active,
                                                halo_alpha,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        blend_over(&mut self.pixels[y * width + x], src, alpha);
                    }
                };
                if fraction == 0 {
                    self.glyph_cache
                        .with_pixels(&mut self.fonts, key, ink, blend);
                } else if let Some(image) = self.glyph_cache.get_image(&mut self.fonts, key) {
                    shifted_pixels(image, ink, fraction, blend);
                }
            }
        }
    }
}

fn scroll_motions(cues: &[Keyframe], theme: &Theme, has_credits: bool) -> Vec<ScrollMotion> {
    let lookahead = (theme.early_scroll_consider_s * 1_000.0).round() as i64;
    let handoff = (theme.lyric_ending_threshold_s * 1_000.0).round() as i64;
    let lyrics_count = cues.len() - usize::from(has_credits);
    let mut motions: Vec<ScrollMotion> = Vec::with_capacity(cues.len());
    let mut index = 0;
    while let Some(cue) = cues.get(index) {
        let mut time_ms = cue.time_ms;
        if index > 0 && index < lyrics_count && handoff > 0 && cues[index - 1].active {
            let previous = &cues[index - 1];
            let end = previous.end_ms.unwrap_or(time_ms).min(time_ms);
            time_ms = end.saturating_sub(handoff).max(previous.time_ms);
        }
        let target_index = if lookahead > 0 && index < lyrics_count {
            cues[..lyrics_count]
                .partition_point(|cue| cue.time_ms <= time_ms.saturating_add(lookahead))
                .saturating_sub(1)
                .max(index)
        } else {
            index
        };
        let target = cues[target_index].target;
        let duration_ms = f64::from(theme.scroll_duration_ms);
        let (start, speed) = motions.last().map_or((cues[0].target, 0.0), |previous| {
            previous.motion(time_ms as f64)
        });
        motions.push(ScrollMotion::new(
            time_ms,
            duration_ms,
            target_index,
            target,
            start,
            speed,
        ));
        index = target_index + 1;
    }
    motions
}

fn blend_over(dst: &mut [u8; 4], src: Color, alpha: u32) {
    if dst[3] != 255 {
        let ink = alpha * 255;
        let behind = u32::from(dst[3]) * (255 - alpha);
        let total = ink + behind;
        for (dst, src) in dst[..3].iter_mut().zip(src.as_rgba()) {
            *dst = ((u32::from(src) * ink + u32::from(*dst) * behind + total / 2) / total) as u8;
        }
        dst[3] = ((total + 127) / 255) as u8;
    } else {
        for (dst, src) in dst[..3].iter_mut().zip(src.as_rgba()) {
            *dst = ((u32::from(src) * alpha + u32::from(*dst) * (255 - alpha) + 127) / 255) as u8;
        }
    }
}

fn shifted_pixels(
    image: &SwashImage,
    ink: Color,
    fraction: u32,
    mut draw: impl FnMut(i32, i32, Color),
) {
    let channels = match image.content {
        SwashContent::Mask => 1,
        SwashContent::Color => 4,
        SwashContent::SubpixelMask => return,
    };
    let stride = image.placement.width as usize * channels;
    if stride == 0 {
        return;
    }
    let x = image.placement.left;
    let y = -image.placement.top - 1;
    // Resample the same bitmap on either side of each pixel row so the lift cannot snap between raster positions.
    let mut previous: &[u8] = &[];
    for (row_index, row) in image.data.chunks_exact(stride).chain([&[][..]]).enumerate() {
        for column in 0..image.placement.width as usize {
            let pixel = if channels == 1 {
                let a = u32::from(previous.get(column).copied().unwrap_or(0)) * (256 - fraction);
                let b = u32::from(row.get(column).copied().unwrap_or(0)) * fraction;
                let alpha = ((a + b + 128) / 256) as u8;
                Color::rgba(ink.r(), ink.g(), ink.b(), alpha)
            } else {
                let index = column * 4;
                let a = previous.get(index..index + 4).unwrap_or(&[0; 4]);
                let b = row.get(index..index + 4).unwrap_or(&[0; 4]);
                let a_weight = u32::from(a[3]) * (256 - fraction);
                let b_weight = u32::from(b[3]) * fraction;
                let alpha = a_weight + b_weight;
                if alpha == 0 {
                    continue;
                }
                let channel = |i: usize| {
                    ((u32::from(a[i]) * a_weight + u32::from(b[i]) * b_weight + alpha / 2) / alpha)
                        as u8
                };
                Color::rgba(
                    channel(0),
                    channel(1),
                    channel(2),
                    ((alpha + 128) / 256) as u8,
                )
            };
            draw(x + column as i32, y + row_index as i32, pixel);
        }
        previous = row;
    }
}

fn color(hex: &str) -> Option<Color> {
    let hex = hex.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let rgba = if hex.len() == 6 {
        (value << 8) | 255
    } else {
        value
    };
    let [r, g, b, a] = rgba.to_be_bytes();
    Some(Color::rgba(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Lyric, Syllable};

    const THEME_VIEWPORT: Viewport = Viewport {
        width: 640,
        height: 480,
    };

    #[test]
    fn richsync_controls_apply_lead_duration_and_glow_to_the_held_span() {
        let timeline =
            Timeline::parse("[00:01]<00:01>First <00:01.40>SecondWord<00:03>\n[00:04]Other line");
        let mut renderer = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                swipe_lead_ratio: 0.1,
                swipe_duration_ratio: 1.6,
                long_word_threshold_ms: Some(1_500),
                long_word_wrap_threshold: Some(6),
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        let glyphs = &renderer.rows[0].glyphs;
        let first = glyphs.iter().find(|glyph| glyph.offset_ms == 0).unwrap();
        assert!(!first.letter_glow);
        assert_eq!(first.glow_ms, 0);
        let held = glyphs.iter().find(|glyph| glyph.offset_ms == 400).unwrap();
        let sweep = held.sweep.as_ref().unwrap();
        assert!(held.letter_glow);
        assert_eq!(
            (sweep.lead_ms, sweep.duration_ms, held.glow_ms),
            (160, 2_560, 1_600)
        );
        let expected = renderer
            .frame_at(Duration::from_millis(2_200))
            .rgba
            .to_vec();
        renderer.frame_at(Duration::from_secs(5));
        assert_eq!(
            renderer.frame_at(Duration::from_millis(2_200)).rgba,
            expected
        );
    }

    #[test]
    fn disabled_richsync_uses_the_configured_whole_line_fade() {
        let timeline = Timeline::parse("[00:01]<00:01>First <00:01.40>word\n[00:04]Next line");
        let mut renderer = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                disable_richsync: true,
                line_synced_animation_delay_ms: Some(50),
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        assert!(renderer.cues[0].syllable_offsets.is_empty());
        assert!(renderer.rows[0].glyphs.iter().all(|glyph| {
            glyph.lift_duration_ms == 0
                && glyph
                    .sweep
                    .as_ref()
                    .is_some_and(|sweep| sweep.whole_span && sweep.duration_ms == 50)
        }));
        let start = renderer.frame_at(Duration::from_secs(1)).rgba.to_vec();
        let midway = renderer
            .frame_at(Duration::from_millis(1_025))
            .rgba
            .to_vec();
        let end = renderer.frame_at(Duration::from_millis(1_050)).rgba;
        assert_ne!(start, midway);
        assert_ne!(midway, end);
    }

    #[test]
    fn early_handoff_groups_cues_and_glides_each_line_at_its_own_speed() {
        let timeline = Timeline::parse(
            "[00:00]First line\n[00:02]Second line\n[00:02.10]Third line\n[00:05]Last line",
        );
        let renderer = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                lyric_ending_threshold_s: 0.4,
                early_scroll_consider_s: 0.55,
                scroll_duration_ms: 200,
                scroll_duration_per_line_ms: 100,
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        assert_eq!(
            renderer
                .scrolls
                .iter()
                .map(|scroll| (scroll.time_ms, scroll.target_cue))
                .collect::<Vec<_>>(),
            [(0, 0), (1_600, 2), (4_600, 3)]
        );
        let during = renderer.scene_at(Duration::from_millis(1_700));
        assert_eq!(during.active_cue, Some(0));
        assert!(renderer.cue_scroll(during, 2) > renderer.cue_scroll(during, 0));
        let settled = renderer.scene_at(Duration::from_millis(2_100));
        assert!(settled.glide.is_none());
        assert_eq!(settled.scroll, renderer.cues[2].target as f32);
        assert_eq!(
            renderer.next_update(Duration::from_millis(1_599)),
            Some(Duration::from_millis(1_600))
        );
    }

    #[test]
    fn passive_scroll_moves_only_untimed_lyrics_and_can_be_disabled() {
        let timeline = Timeline::from_unsynced(vec![
            "First line".into(),
            "Second line".into(),
            "Third line".into(),
        ]);
        let theme = Theme {
            passive_scroll_seconds_per_line: Some(2.0),
            ..Theme::default()
        };
        let time = Duration::from_secs(1);
        let mut renderer = Renderer::new(&timeline, THEME_VIEWPORT, &theme, []).unwrap();
        let halfway = (renderer.cues[0].target + renderer.cues[1].target) as f32 * 0.5;
        assert_eq!(renderer.scene_at(time).scroll, halfway);
        assert_eq!(renderer.frame_at(time).active_cue, None);
        assert_eq!(renderer.next_update(time), Some(time));
        assert_eq!(renderer.next_update(Duration::from_secs(4)), None);
        let still = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                passive_scroll_enabled: Some(false),
                ..theme.clone()
            },
            [],
        )
        .unwrap();
        assert_eq!(still.scene_at(time).scroll, still.cues[0].target as f32);
        let timed = Timeline::parse("[00:00]First line\n[00:02]Second line");
        let timed = Renderer::new(&timed, THEME_VIEWPORT, &theme, []).unwrap();
        assert_eq!(timed.scene_at(time).scroll, timed.cues[0].target as f32);
    }

    #[test]
    fn credits_are_opt_in_and_have_no_seek_target() {
        let timeline = Timeline::parse("[au:Writer Name]\n[00:01]Last line");
        let mut renderer = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                hide_credits: Some(false),
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        assert_eq!(renderer.credits, Some(1));
        assert_eq!(renderer.cues[1].time_ms, 3_000);
        assert_eq!(renderer.frame_at(Duration::from_secs(4)).active_cue, None);
        assert!(renderer.visible_cues().any(|cue| cue.cue == 1));
        for theme in [
            Theme::default(),
            Theme {
                hide_credits: Some(true),
                ..Theme::default()
            },
        ] {
            assert_eq!(
                Renderer::new(&timeline, THEME_VIEWPORT, &theme, [])
                    .unwrap()
                    .cues
                    .len(),
                1
            );
        }
    }

    #[test]
    fn translucent_lyrics_blend_over_a_translucent_scroll_background() {
        let timeline = Timeline::parse("[00:00.00]Active line\n[00:04.00]Next line");
        let theme = Theme {
            background: "#0000ff80".into(),
            active_color: "#ff000080".into(),
            inactive_color: "#00ff0040".into(),
            ..Theme::default()
        };
        let viewport = Viewport {
            width: 640,
            height: 480,
        };
        let mut renderer = Renderer::new(&timeline, viewport, &theme, []).unwrap();
        let frame = renderer.frame_at(Duration::from_secs(1));
        for expected in [[0, 0, 255, 128], [170, 0, 85, 192], [0, 102, 153, 160]] {
            assert!(frame.rgba.chunks_exact(4).any(|pixel| pixel == expected));
        }
    }

    #[test]
    fn stage_pixels_and_geometry_follow_cue_ends_and_backward_seeks() {
        let timeline = Timeline::from_lyrics(vec![
            Lyric {
                text: "First".into(),
                start_ms: 100,
                end_ms: Some(250),
                syllables: vec![],
            },
            Lyric {
                text: "Last".into(),
                start_ms: 500,
                end_ms: None,
                syllables: vec![Syllable {
                    byte_start: 4,
                    offset_ms: 300,
                }],
            },
        ])
        .unwrap();
        let at = Duration::from_millis;
        let viewport = Viewport {
            width: 640,
            height: 360,
        };
        let mut renderer =
            Renderer::new_with_layout(&timeline, viewport, &Theme::default(), [], Layout::Stage)
                .unwrap();
        assert!(renderer.frame_at(at(99)).rgba.iter().all(|&byte| byte == 0));
        assert_eq!(renderer.next_update(at(100)), Some(at(100)));
        let frame = renderer.frame_at(at(100));
        assert_eq!(frame.active_cue, Some(0));
        let first = frame.rgba.to_vec();
        assert!(
            first
                .chunks_exact(4)
                .any(|pixel| pixel[3] > 0 && pixel[3] < 255)
        );
        let first_box = renderer.stage_box().unwrap();
        assert_eq!(renderer.visible_cues().collect::<Vec<_>>(), [first_box]);
        for end in [250, 2_800] {
            let frame = renderer.frame_at(at(end));
            assert_eq!(frame.active_cue, None);
            assert!(frame.rgba.iter().all(|&byte| byte == 0));
            assert_eq!(renderer.stage_box(), None);
            assert!(renderer.visible_cues().next().is_none());
        }
        assert_eq!(renderer.next_update(at(500)), Some(at(500)));
        assert_eq!(renderer.next_update(at(1500)), Some(at(2_800)));
        assert_eq!(renderer.frame_at(at(2_799)).active_cue, Some(1));
        assert_eq!(renderer.next_update(at(2_800)), None);
        assert_eq!(renderer.frame_at(at(100)).rgba, first);
        assert_eq!(renderer.stage_box(), Some(first_box));

        let mut scroll = Renderer::new(&timeline, viewport, &Theme::default(), []).unwrap();
        assert_eq!(scroll.frame_at(at(250)).active_cue, None);
        assert_eq!(scroll.frame_at(at(2_800)).active_cue, Some(1));
        assert_eq!(scroll.stage_box(), None);
    }

    fn fixture(theme: &Theme) -> Renderer {
        let timeline = Timeline::parse(include_str!("../fixtures/chorus.lrc"));
        Renderer::new(
            &timeline,
            Viewport {
                width: 640,
                height: 360,
            },
            theme,
            [],
        )
        .unwrap()
    }

    #[test]
    fn backward_seek_matches_playback_and_break_clears_highlighting() {
        let mut renderer = fixture(&Theme::default());
        assert!(renderer.rows.iter().filter(|row| row.cue == 1).count() > 1);
        assert_eq!(renderer.rows[0].glyphs[0].physical.x, 64);
        assert_eq!(renderer.rows[1].glyphs[0].physical.x, 64);
        let at = |ms| Duration::from_millis(ms);
        for i in 0..120 {
            renderer.frame_at(Duration::from_secs_f64(f64::from(i) / 60.0));
        }
        assert_eq!(renderer.frame_at(at(1999)).active_cue, Some(1));
        let frame = renderer.frame_at(at(2133));
        assert_eq!(frame.active_cue, Some(4));
        let pixels = frame.rgba.to_vec();
        assert!(
            pixels
                .chunks_exact(4)
                .any(|pixel| pixel == [247, 240, 224, 255])
        );
        let frame = renderer.frame_at(at(2650));
        assert_eq!(frame.active_cue, None);
        assert!(
            !frame
                .rgba
                .chunks_exact(4)
                .any(|pixel| pixel == [247, 240, 224, 255])
        );
        assert_eq!(renderer.frame_at(at(2133)).rgba, pixels);
    }

    #[test]
    fn lyric_hit_areas_follow_wrapped_lines_and_exclude_breaks() {
        let mut renderer = fixture(&Theme::default());
        let at = Duration::from_millis;
        assert!(renderer.visible_cues().next().is_none());

        renderer.frame_at(at(1200));
        let before = renderer
            .visible_cues()
            .find(|bounds| bounds.cue == 1)
            .unwrap();
        assert_eq!(before.x, 64.0);
        assert!(before.height >= 2.0 * renderer.line_height - 0.001);

        renderer.frame_at(at(1400));
        let during = renderer
            .visible_cues()
            .find(|bounds| bounds.cue == 1)
            .unwrap();
        assert!(during.y < before.y);
        assert_eq!(during.width, before.width);

        renderer.frame_at(at(2650));
        let visible: Vec<_> = renderer.visible_cues().collect();
        assert!(visible.iter().all(|bounds| bounds.cue != 6));
        assert!(visible.iter().all(|bounds| {
            bounds.y >= 0.0 && bounds.height > 0.0 && bounds.height <= 360.0 - bounds.y
        }));
    }

    #[test]
    fn schedules_frames_only_during_motion_or_at_a_cue() {
        let mut renderer = fixture(&Theme::default());
        let at = Duration::from_millis;
        assert_eq!(renderer.next_update(at(0)), Some(at(400)));
        assert_eq!(renderer.next_update(at(400)), Some(at(1200)));
        assert_eq!(renderer.next_update(at(1201)), Some(at(1201)));
        assert_eq!(renderer.next_update(at(1450)), Some(at(2000)));
        assert_eq!(renderer.next_update(at(6000)), None);
        assert!(renderer.frame_at(at(1500)).redrawn);
        assert!(!renderer.frame_at(at(1501)).redrawn);
    }

    #[test]
    fn timed_highlight_sweeps_through_letters_with_lift_disabled() {
        let timeline = Timeline::parse(include_str!("../fixtures/chorus-syllables.lrc"));
        let viewport = Viewport {
            width: 640,
            height: 360,
        };
        let mut renderer = Renderer::new_with_layout(
            &timeline,
            viewport,
            &Theme {
                syllable_lift_px: 0.0,
                ..Theme::default()
            },
            [],
            Layout::Stage,
        )
        .unwrap();
        let at = Duration::from_millis;
        let glyphs = &renderer.rows[0].glyphs;
        let last_letter = glyphs[3].physical.x as usize;
        let next_word = glyphs
            .iter()
            .find(|glyph| glyph.offset_ms == 250)
            .unwrap()
            .physical
            .x as usize;
        let max_ink = |rgba: &[u8], from, to| {
            rgba.chunks_exact(4)
                .enumerate()
                .filter_map(|(index, pixel)| {
                    let x = index % viewport.width as usize;
                    (x >= from && x < to && pixel[3] == 255).then_some(pixel[0])
                })
                .max()
                .unwrap()
        };
        assert_eq!(renderer.next_update(at(399)), Some(at(400)));
        assert_eq!(renderer.next_update(at(525)), Some(at(525)));
        assert_eq!(
            max_ink(renderer.frame_at(at(400)).rgba, 0, last_letter),
            118
        );
        let middle = renderer.frame_at(at(525)).rgba.to_vec();
        assert_eq!(max_ink(&middle, 0, last_letter), 247);
        assert_eq!(max_ink(&middle, last_letter, next_word), 118);
        assert!(
            middle
                .chunks_exact(4)
                .any(|pixel| pixel[3] == 255 && (119..247).contains(&pixel[0]))
        );
        assert_eq!(
            max_ink(renderer.frame_at(at(650)).rgba, last_letter, next_word),
            247
        );
        assert_eq!(renderer.frame_at(at(525)).rgba, middle);
    }

    #[test]
    fn syllable_rise_moves_only_the_timed_ink_and_replays_exactly() {
        let timeline = Timeline::parse(include_str!("../fixtures/chorus-syllables.lrc"));
        let viewport = Viewport {
            width: 720,
            height: 1080,
        };
        let mut lifted = Renderer::new_with_layout(
            &timeline,
            viewport,
            &Theme {
                syllable_lift_px: 8.0,
                syllable_lift_easing: Easing::Linear,
                ..Theme::default()
            },
            [],
            Layout::Stage,
        )
        .unwrap();
        let theme = serde_json::from_str(r#"{"syllable_lift_px":0}"#).unwrap();
        let mut still =
            Renderer::new_with_layout(&timeline, viewport, &theme, [], Layout::Stage).unwrap();
        let at = Duration::from_millis;
        let baseline = lifted.frame_at(at(400)).rgba.to_vec();
        let bounds = lifted.visible_cues().collect::<Vec<_>>();
        let rising = lifted.frame_at(at(525)).rgba.to_vec();
        assert_eq!(lifted.visible_cues().collect::<Vec<_>>(), bounds);
        let row_end = (bounds[0].y + lifted.line_height) as usize * viewport.width as usize;
        let next_x = lifted.rows[0]
            .glyphs
            .iter()
            .find(|glyph| glyph.offset_ms == 250)
            .unwrap()
            .physical
            .x as usize;
        let active_pixels = |rgba: &[u8]| {
            rgba.chunks_exact(4)
                .take(row_end)
                .enumerate()
                .filter_map(|(index, pixel)| {
                    (pixel[3] == 255 && index % (viewport.width as usize) < next_x).then_some(index)
                })
                .collect::<Vec<_>>()
        };
        let active = active_pixels(&baseline);
        assert!(!active.is_empty());
        assert!(
            active_pixels(&rising).into_iter().eq(active
                .into_iter()
                .map(|index| index - viewport.width as usize))
        );
        let stride = viewport.width as usize * 4;
        assert!(
            baseline
                .chunks_exact(stride)
                .zip(rising.chunks_exact(stride))
                .all(|(before, after)| before[next_x * 4..] == after[next_x * 4..])
        );
        assert_eq!(
            active_pixels(still.frame_at(at(525)).rgba),
            active_pixels(&baseline)
        );
        assert_eq!(lifted.next_update(at(525)), Some(at(525)));
        assert_eq!(still.next_update(at(525)), Some(at(525)));
        let held = lifted.frame_at(at(6900)).rgba.to_vec();
        assert_ne!(still.frame_at(at(6900)).rgba, held);
        assert_eq!(lifted.next_update(at(6900)), Some(at(8200)));
        assert!(!lifted.frame_at(at(6901)).redrawn);
        assert_eq!(lifted.frame_at(at(525)).rgba, rising);
    }

    #[test]
    fn outgoing_lift_settles_during_the_scroll_transition() {
        let timeline =
            Timeline::parse("[00:00.400]<00:00.400>Hold <00:00.480>late\n[00:00.450]Next line");
        let viewport = Viewport {
            width: 960,
            height: 540,
        };
        let theme = Theme {
            syllable_lift_px: 60.0,
            ..Theme::default()
        };
        let mut renderer = Renderer::new(&timeline, viewport, &theme, []).unwrap();
        let still_theme = Theme {
            syllable_lift_px: 0.0,
            ..theme.clone()
        };
        let mut still = Renderer::new(&timeline, viewport, &still_theme, []).unwrap();
        let at = Duration::from_millis;
        let outgoing = renderer.frame_at(at(480));
        assert_eq!(outgoing.active_cue, Some(1));
        assert_ne!(outgoing.rgba, still.frame_at(at(480)).rgba);
        assert_eq!(renderer.next_update(at(480)), Some(at(480)));
        assert_eq!(
            renderer.frame_at(at(700)).rgba,
            still.frame_at(at(700)).rgba
        );
        assert_eq!(renderer.next_update(at(700)), None);
        let stage =
            Renderer::new_with_layout(&timeline, viewport, &theme, [], Layout::Stage).unwrap();
        assert_eq!(stage.next_update(at(480)), Some(at(2450)));
    }

    #[test]
    fn longer_spans_use_the_next_inline_timestamp() {
        let timeline = Timeline::parse("[00:00.40]Slow <00:02.40>word<00:04.90>");
        let renderer = Renderer::new(
            &timeline,
            Viewport {
                width: 720,
                height: 1080,
            },
            &Theme::default(),
            [],
        )
        .unwrap();
        let glyphs = &renderer.rows[0].glyphs;
        assert_eq!(glyphs.first().unwrap().lift_duration_ms, 2000);
        assert_eq!(glyphs.last().unwrap().lift_duration_ms, 2500);
        assert_eq!(
            glyphs.first().unwrap().sweep.as_ref().unwrap().duration_ms,
            2000
        );
        assert_eq!(
            glyphs.last().unwrap().sweep.as_ref().unwrap().duration_ms,
            2500
        );
        let at = Duration::from_millis;
        assert_eq!(renderer.next_update(at(4000)), Some(at(4000)));
        assert_eq!(renderer.next_update(at(4900)), None);
    }

    #[test]
    fn regular_lrc_lifts_single_word_lines_from_the_line_timestamp() {
        let timeline = Timeline::parse("[00:01]Rise!\n[00:03]Two words");
        let viewport = Viewport {
            width: 640,
            height: 480,
        };
        let mut renderer =
            Renderer::new_with_layout(&timeline, viewport, &Theme::default(), [], Layout::Stage)
                .unwrap();
        let still_theme = Theme {
            syllable_lift_px: 0.0,
            ..Theme::default()
        };
        let mut still =
            Renderer::new_with_layout(&timeline, viewport, &still_theme, [], Layout::Stage)
                .unwrap();
        let at = Duration::from_millis;
        assert_eq!(renderer.next_update(at(999)), Some(at(1000)));
        assert_eq!(
            renderer.frame_at(at(1000)).rgba,
            still.frame_at(at(1000)).rgba
        );
        assert_eq!(renderer.next_update(at(1500)), Some(at(1500)));
        assert_ne!(
            renderer.frame_at(at(1500)).rgba,
            still.frame_at(at(1500)).rgba
        );
        assert_eq!(
            renderer.frame_at(at(3500)).rgba,
            still.frame_at(at(3500)).rgba
        );
        assert_eq!(renderer.next_update(at(3500)), Some(at(5000)));
    }

    #[test]
    fn a_single_word_sweep_finishes_before_a_pause_between_cues() {
        let timeline = Timeline::parse(
            "[00:03.66]Yeah\n[00:10.50]Yeah\n[00:15.31]Yeah\n[00:20.35]Yep\n[00:20.55]Two words",
        );
        let theme = Theme {
            syllable_lift_px: 0.0,
            ..Theme::default()
        };
        let viewport = Viewport {
            width: 640,
            height: 480,
        };
        let mut renderer =
            Renderer::new_with_layout(&timeline, viewport, &theme, [], Layout::Stage).unwrap();
        let at = Duration::from_millis;
        for (start, next) in [(3660, 10500), (10500, 15310), (15310, 20350)] {
            assert_eq!(renderer.next_update(at(start + 329)), Some(at(start + 329)));
            assert_eq!(renderer.next_update(at(start + 330)), Some(at(next)));
            let settled = renderer.frame_at(at(start + 330));
            assert!(
                settled
                    .rgba
                    .chunks_exact(4)
                    .any(|pixel| pixel == [247, 240, 224, 255])
            );
            assert!(!renderer.frame_at(at(next - 1)).redrawn);
        }
        let last = renderer.rows[3].glyphs[0].sweep.as_ref().unwrap();
        assert_eq!(last.duration_ms, 200);
    }

    #[test]
    fn syllable_rise_moves_up_on_each_frame_at_a_web_viewport_size() {
        let timeline = Timeline::parse("[00:01]<00:01>Rise<00:02>");
        let viewport = Viewport {
            width: 640,
            height: 480,
        };
        let mut renderer =
            Renderer::new_with_layout(&timeline, viewport, &Theme::default(), [], Layout::Stage)
                .unwrap();
        let mut previous = f64::INFINITY;
        for frame in 0..=36 {
            let time = Duration::from_secs(1) + Duration::from_secs_f64(f64::from(frame) / 60.0);
            let mut mass = 0;
            let mut moment = 0;
            for (row, pixels) in renderer
                .frame_at(time)
                .rgba
                .chunks_exact(viewport.width as usize * 4)
                .enumerate()
            {
                let alpha: usize = pixels
                    .iter()
                    .skip(3)
                    .step_by(4)
                    .map(|&value| usize::from(value))
                    .sum();
                mass += alpha;
                moment += alpha * row;
            }
            let center = moment as f64 / mass as f64;
            assert!(
                center < previous,
                "frame {frame}: {center} after {previous}"
            );
            previous = center;
        }
    }

    #[test]
    fn fast_cues_preserve_momentum_and_settle_at_the_latest_target() {
        let renderer = fixture(&Theme::default());
        for next in 3..=5 {
            let scroll = &renderer.scrolls[next];
            let previous = renderer.scrolls[next - 1].motion(scroll.time_ms as f64);
            let current = scroll.motion(scroll.time_ms as f64);
            assert!((current.0 - previous.0).abs() < 1e-9);
            assert!((current.1 - previous.1).abs() < 1e-9);
        }
        let settled = renderer.scene_at(Duration::from_millis(2400));
        assert_eq!(settled.active_cue, Some(5));
        assert_eq!(settled.scroll, renderer.cues[5].target as f32);
    }

    #[test]
    fn zero_duration_jumps_to_the_new_active_group() {
        let renderer = fixture(&Theme {
            scroll_duration_ms: 0,
            ..Theme::default()
        });
        let scene = renderer.scene_at(Duration::from_millis(2050));
        assert_eq!(scene.active_cue, Some(3));
        assert_eq!(scene.scroll, renderer.cues[3].target as f32);
    }
}
