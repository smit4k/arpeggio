use std::time::Duration;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FeatureTag, FontFeatures, FontSystem, LayoutGlyph,
    LineIter, Metrics, PhysicalGlyph, Shaping, SubpixelBin, SwashCache, SwashContent, SwashImage,
    Weight, Wrap, fontdb,
};
use thiserror::Error;

use crate::{
    Easing, Theme, Timeline,
    playback::{
        INACTIVE_SCALE, Playback, STAGGER_LINES, Spring, distance_opacity, focus_duration,
        focus_progress, glow_progress, lift_progress, motion_remaining, stagger_delay,
        sweep_progress,
    },
    theme::rgba,
};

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
    stagger_ms: f64,
    playback: Playback,
    motion_windows: Vec<(i64, i64)>,
    colors: [Color; 3],
    focus: f32,
    line_height: f32,
    scroll_duration_ms: f64,
    lift_distance: f64,
    lift_easing: Easing,
    line_lift: f32,
    distance_fade: f32,
    pitch: f32,
    last_frame: Option<Scene>,
}

struct Row {
    cue: usize,
    top: f32,
    baseline: f32,
    glyphs: Vec<Glyph>,
}

struct Glyph {
    layout: LayoutGlyph,
    physical: PhysicalGlyph,
    offset_ms: i64,
    lift_duration_ms: i64,
    sweep: Option<GlyphSweep>,
    glow_ms: i64,
    letter_glow: bool,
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
    top: f32,
    bottom: f32,
    width: f32,
    target: f64,
    rtl: bool,
}

struct ScrollMotion {
    time_ms: i64,
    target_cue: usize,
    spring: Spring,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scene {
    active_cue: Option<usize>,
    scroll: f32,
    highlighted_through_ms: i64,
    motion_time_ms: Option<f64>,
    /// The playback time while a scroll is under way, when each cue samples its own position.
    scroll_time_ms: Option<f64>,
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
        theme.validate()?;
        let colors = [
            &theme.background,
            &theme.inactive_color,
            &theme.active_color,
        ]
        .map(|hex| {
            let [r, g, b, a] = rgba(hex).expect("validated theme color");
            Color::rgba(r, g, b, a)
        });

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
        let duration_for = |distance| {
            duration_for_distance
                .and_then(|resolve| resolve(distance))
                .map_or_else(
                    || {
                        f64::from(theme.scroll_duration_ms)
                            + f64::from(theme.scroll_duration_per_line_ms) * distance as f64
                    },
                    f64::from,
                )
        };
        let duration = if layout == Layout::Scroll {
            duration_for(1)
        } else {
            0.0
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
        let credits = Playback::credits_cue(timeline, layout, theme);
        let playback = Playback::new(timeline, layout, theme, credits.as_ref());
        let mut cues = Vec::with_capacity(playback.cues.len());
        let mut motion_windows = Vec::new();
        let mut top = 0.0;
        for (index, cue) in timeline.cues().iter().chain(credits.as_ref()).enumerate() {
            let timing = &playback.cues[index];
            let end_ms = timing.end_ms;
            let group_top = top;
            let mut group_width = 0.0_f32;
            let mut rtl = false;
            for (line_index, text) in cue.lines.iter().enumerate() {
                let runs = &timing.lines[line_index];
                let timed = runs.len() > 1;
                let line_attrs = if timed { &timed_attrs } else { &attrs };
                let char_bytes: Vec<_> = if runs.iter().any(|run| run.highlight_ms > 0) {
                    text.char_indices().map(|(byte, _)| byte).collect()
                } else {
                    Vec::new()
                };
                let trimmed_chars: Vec<_> = runs
                    .iter()
                    .map(|run| {
                        let span_text = &text[run.bytes.clone()];
                        let trimmed_start = span_text.trim_start();
                        let first_byte = run.bytes.start + span_text.len() - trimmed_start.len();
                        (
                            char_bytes.partition_point(|&byte| byte < first_byte),
                            char_bytes.partition_point(|&byte| {
                                byte < first_byte + trimmed_start.trim_end().len()
                            }),
                        )
                    })
                    .collect();
                for run in runs {
                    motion_windows.extend(run.motion_window(cue.time_ms, end_ms));
                }
                buffer.set_text(text, line_attrs, Shaping::Advanced, Some(Align::Left));
                buffer.shape_until_scroll(&mut fonts, false);
                let line_starts: Vec<_> = if timed {
                    LineIter::new(text).map(|(bytes, _)| bytes.start).collect()
                } else {
                    Vec::new()
                };
                let mut bottom: f32 = 0.0;
                for line in buffer.layout_runs() {
                    if line_index == 0 && line.line_top == 0.0 {
                        rtl = line.rtl;
                    }
                    group_width = group_width.max(line.line_w);
                    let line_start = line_starts.get(line.line_i).copied().unwrap_or(0);
                    let glyphs = line
                        .glyphs
                        .iter()
                        .map(|glyph| {
                            let next = runs[1..]
                                .partition_point(|run| run.bytes.start <= line_start + glyph.start);
                            let motion = &runs[next];
                            let (first_char, last_char) = trimmed_chars[next];
                            let sweep = (motion.highlight_ms > 0).then(|| {
                                let first = char_bytes
                                    .partition_point(|&byte| byte < line_start + glyph.start);
                                let last = char_bytes
                                    .partition_point(|&byte| byte < line_start + glyph.end)
                                    .min(last_char);
                                let x = glyph.x;
                                let (x, advance) = if glyph.level.is_rtl() {
                                    (x + glyph.w, -glyph.w)
                                } else {
                                    (x, glyph.w)
                                };
                                GlyphSweep {
                                    duration_ms: motion.highlight_ms,
                                    lead_ms: motion.lead_ms,
                                    whole_span: motion.whole_span,
                                    span_chars: (last_char - first_char) as f32,
                                    first_char: first.saturating_sub(first_char) as f32,
                                    cluster_chars: last.saturating_sub(first).max(1) as f32,
                                    x,
                                    advance,
                                }
                            });
                            Glyph {
                                layout: glyph.clone(),
                                physical: glyph
                                    .physical((width * 0.1, line.line_y - line.line_top), 1.0),
                                offset_ms: motion.offset_ms,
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
                        baseline: line.line_y - line.line_top,
                        glyphs,
                    });
                    bottom = line.line_top + line.line_height;
                }
                top += bottom;
            }
            top = top.max(group_top + line_height);
            let target = f64::from((group_top + top) * 0.5);
            if duration > 0.0 && !playback.unsynced && timing.active {
                motion_windows.push((
                    cue.time_ms,
                    cue.time_ms
                        .saturating_add(focus_duration(duration).ceil() as i64),
                ));
                if let Some(end) = end_ms {
                    motion_windows.push((end, end.saturating_add(duration.ceil() as i64)));
                }
            }
            cues.push(Keyframe {
                top: group_top,
                bottom: top,
                width: group_width.min(width * 0.8),
                target,
                rtl,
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
        let scrolls = if layout == Layout::Scroll && !playback.unsynced {
            scroll_motions(&cues, theme, &playback)
        } else {
            Vec::new()
        };
        let scroll_durations: Vec<_> = if !scrolls.is_empty()
            && (duration_for_distance.is_some() || theme.scroll_duration_per_line_ms > 0)
        {
            (0..cues.len()).map(duration_for).collect()
        } else {
            Vec::new()
        };
        let max_scroll_ms = if scroll_durations.is_empty() {
            f64::from(theme.scroll_duration_ms)
        } else {
            scroll_durations.iter().copied().fold(0.0, f64::max)
        };
        let synced_scroll = layout == Layout::Scroll && !playback.unsynced;
        let stagger_ms = if synced_scroll && max_scroll_ms > 0.0 {
            f64::from(theme.scroll_stagger_ms)
        } else {
            0.0
        };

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
            stagger_ms,
            playback,
            motion_windows,
            colors,
            focus: height * theme.focus_position,
            line_height,
            scroll_duration_ms: duration,
            lift_distance: f64::from(theme.syllable_lift_px) * f64::from(size) / 72.0,
            lift_easing: theme.syllable_lift_easing,
            line_lift: if synced_scroll {
                theme.active_line_lift_px * size / 72.0
            } else {
                0.0
            },
            distance_fade: if synced_scroll {
                theme.distance_fade
            } else {
                0.0
            },
            pitch: line_height + size * 0.24,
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
            active_cue: scene
                .active_cue
                .filter(|cue| Some(*cue) != self.playback.credits),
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
                let focus = self.cue_focus(scene, index);
                let offset = self.focus - self.cue_scroll(scene, index) - self.line_lift * focus;
                let scale = cue_scale(focus);
                let inset = (cue.bottom - cue.top) * (1.0 - scale) / 2.0;
                let y = (cue.top + offset + inset).max(0.0);
                let clipped_height = (cue.bottom + offset - inset).min(height) - y;
                (cue.width > 0.0 && clipped_height > 0.0).then_some(CueBounds {
                    cue: index,
                    x: self.cue_left(cue, scale),
                    y,
                    width: cue.width * scale,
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
        self.playback.credits.is_some()
    }

    /// Returns the current time during animation, or the next timestamp that changes the scene.
    /// Returns `None` when the frame will stay static for the rest of playback.
    pub fn next_update(&self, time: Duration) -> Option<Duration> {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        if self.playback.unsynced {
            return self
                .playback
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
        let current = self.playback.current(time_ms);
        let next = current.map_or(0, |index| index + 1);
        let mut update_ms = self.playback.cues.get(next).map(|cue| cue.time_ms);
        let scroll = self
            .scrolls
            .partition_point(|scroll| scroll.time_ms as f64 <= time_ms);
        if self.scroll_chain(time_ms).is_some() {
            return Some(time);
        }
        if let Some(motion) = self.scrolls.get(scroll) {
            update_ms = Some(update_ms.map_or(motion.time_ms, |next| next.min(motion.time_ms)));
        }
        if let Some(index) = self.playback.active(current, time_ms) {
            let cue = &self.playback.cues[index];
            update_ms = [
                update_ms,
                cue.end_ms,
                cue.next_syllable(time_ms - cue.time_ms as f64),
            ]
            .into_iter()
            .flatten()
            .min();
        }
        update_ms.map(|ms| Duration::from_millis(ms as u64))
    }

    fn motion_window_end(&self, time_ms: f64) -> Option<f64> {
        let next = self
            .motion_windows
            .partition_point(|&(start, _)| start as f64 <= time_ms);
        self.motion_windows[..next]
            .last()
            .map(|&(_, end)| end as f64)
    }

    /// The first and last scroll triggers of a motion still under way, counting the delay of
    /// the line that trails it furthest.
    fn scroll_chain(&self, time_ms: f64) -> Option<(usize, usize)> {
        let window = self.max_scroll_ms + stagger_delay(self.stagger_ms, STAGGER_LINES);
        let last = self
            .scrolls
            .partition_point(|motion| motion.time_ms as f64 <= time_ms)
            .checked_sub(1)?;
        if window <= 0.0 || time_ms - self.scrolls[last].time_ms as f64 >= window {
            return None;
        }
        let mut first = last;
        while first > 0
            && ((self.scrolls[first].time_ms - self.scrolls[first - 1].time_ms) as f64) < window
        {
            first -= 1;
        }
        let target = self.scrolls[last].spring.target;
        (self.settled_before(first) != target
            || self.scrolls[first..last]
                .iter()
                .any(|motion| motion.spring.target != target))
        .then_some((first, last))
    }

    fn settled_before(&self, first: usize) -> f64 {
        first
            .checked_sub(1)
            .map_or(self.cues[0].target, |i| self.scrolls[i].spring.target)
    }

    fn scroll_range(&self, scene: Scene) -> (f32, f32) {
        let Some((first, last)) = scene
            .scroll_time_ms
            .and_then(|time| self.scroll_chain(time))
        else {
            return (scene.scroll, scene.scroll);
        };
        let start = self.settled_before(first) as f32;
        let (low, high) = self.scrolls[first..=last].iter().fold(
            (start.min(scene.scroll), start.max(scene.scroll)),
            |(low, high), motion| {
                let target = motion.spring.target as f32;
                (low.min(target), high.max(target))
            },
        );
        let padding = (high - low) * 0.02 + self.line_height;
        (low - padding, high + padding)
    }

    /// A cue's position along the scroll it follows, before the stagger delays it.
    fn base_scroll(&self, cue: usize, time_ms: f64) -> f64 {
        let Some(last) = self
            .scrolls
            .partition_point(|motion| motion.time_ms as f64 <= time_ms)
            .checked_sub(1)
        else {
            return self.cues[0].target;
        };
        if self.scroll_durations.is_empty() {
            return self.scrolls[last].spring.sample(time_ms).0;
        }
        let duration =
            |motion: &ScrollMotion| self.scroll_durations[cue.abs_diff(motion.target_cue)];
        let mut first = last;
        while first > 0
            && ((self.scrolls[first].time_ms - self.scrolls[first - 1].time_ms) as f64)
                < duration(&self.scrolls[first - 1])
        {
            first -= 1;
        }
        let mut state = (self.settled_before(first), 0.0);
        for index in first..=last {
            let motion = &self.scrolls[index];
            let end = if index == last {
                time_ms
            } else {
                self.scrolls[index + 1].time_ms as f64
            };
            state = Spring::new(
                motion.time_ms as f64,
                duration(motion),
                motion.spring.target,
                state,
            )
            .sample(end);
        }
        state.0
    }

    /// Fractional cue index at a scroll position.
    fn cue_position(&self, scroll: f64) -> f64 {
        let next = self.cues.partition_point(|cue| cue.target <= scroll);
        if next == 0 {
            return 0.0;
        }
        let Some(after) = self.cues.get(next) else {
            return (next - 1) as f64;
        };
        let before = self.cues[next - 1].target;
        (next - 1) as f64 + (scroll - before) / (after.target - before)
    }

    /// Lines past the lead position, in the direction of travel, replay the same motion a
    /// little later so a cue change ripples down the view instead of moving it as one slab.
    fn cue_scroll_at(&self, cue: usize, time_ms: f64) -> f64 {
        let base = self.base_scroll(cue, time_ms);
        if self.stagger_ms == 0.0 {
            return base;
        }
        let Some(last) = self
            .scrolls
            .partition_point(|motion| motion.time_ms as f64 <= time_ms)
            .checked_sub(1)
        else {
            return base;
        };
        let direction = (self.scrolls[last].spring.target - self.settled_before(last)).signum();
        let behind = (cue as f64 - self.cue_position(base)) * direction;
        let delay = stagger_delay(self.stagger_ms, behind);
        if delay > 0.0 {
            self.base_scroll(cue, time_ms - delay)
        } else {
            base
        }
    }

    fn cue_scroll(&self, scene: Scene, cue: usize) -> f32 {
        scene
            .scroll_time_ms
            .map_or(scene.scroll, |time| self.cue_scroll_at(cue, time) as f32)
    }

    /// How far a cue has come into focus, from zero to one.
    fn cue_focus(&self, scene: Scene, index: usize) -> f32 {
        if self.layout == Layout::Stage || self.playback.unsynced {
            return 1.0;
        }
        let cue = &self.playback.cues[index];
        match scene.motion_time_ms {
            Some(time) if self.scroll_duration_ms > 0.0 && cue.active => {
                let start = cue.time_ms as f64;
                let end = cue.end_ms.map_or(f64::INFINITY, |end| end as f64);
                focus_progress(
                    time.min(end) - start,
                    time - end,
                    focus_duration(self.scroll_duration_ms),
                )
            }
            _ => f32::from(scene.active_cue == Some(index)),
        }
    }

    /// Opacity from a cue's distance to the focus line, so lines fall away from the active one.
    fn cue_opacity(&self, scene: Scene, index: usize) -> f32 {
        if self.distance_fade == 0.0 {
            return 1.0;
        }
        let distance = self.cues[index].target as f32 - self.cue_scroll(scene, index);
        distance_opacity(self.distance_fade, distance / self.pitch)
    }

    fn cue_left(&self, cue: &Keyframe, scale: f32) -> f32 {
        self.viewport.width as f32 * 0.1
            + if cue.rtl {
                cue.width * (1.0 - scale)
            } else {
                0.0
            }
    }

    fn scene_at(&self, time: Duration) -> Scene {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        let current = self.playback.current(time_ms);
        let blank = |scroll, motion_time_ms, scroll_time_ms| Scene {
            active_cue: None,
            scroll,
            highlighted_through_ms: i64::MIN,
            motion_time_ms,
            scroll_time_ms,
        };
        if self.playback.unsynced {
            let position = self.playback.passive_position(time_ms);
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
        let scroll_time_ms = self.scroll_chain(time_ms).map(|_| time_ms);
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
                    motion.spring.sample(time_ms).0
                } else {
                    motion.spring.target
                }
            },
        ) as f32;
        if current.is_none() {
            return blank(scroll, None, scroll_time_ms);
        }
        let motion_time_ms = self.motion_window_end(time_ms).map(|end| time_ms.min(end));
        let Some(index) = self.playback.active(current, time_ms) else {
            return blank(scroll, motion_time_ms, scroll_time_ms);
        };
        let timing = &self.playback.cues[index];
        Scene {
            active_cue: Some(index),
            scroll: if self.layout == Layout::Stage {
                let cue = &self.cues[index];
                let space = self.viewport.height as f32 - (cue.bottom - cue.top);
                let margin = (self.lift_distance as f32 + 1.0).min(space.max(0.0) / 2.0);
                let target = cue.target as f32;
                if space >= 0.0 {
                    self.focus + cue.top
                        - (self.focus - target + cue.top).clamp(margin, space - margin)
                } else {
                    target
                }
            } else {
                scroll
            },
            highlighted_through_ms: timing.highlighted_through(time_ms - timing.time_ms as f64),
            motion_time_ms,
            scroll_time_ms,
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
            let cue = self.playback.current(time_ms).expect("stage cue is active");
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
            let focus = self.cue_focus(scene, row.cue);
            let scale = cue_scale(focus);
            let group = &self.cues[row.cue];
            let x_origin = self.cue_left(group, scale);
            let center = group.target as f32;
            let baseline = center + (row.top - center) * scale - self.line_lift * focus
                + (self.focus - self.cue_scroll(scene, row.cue));
            let (base_y, subpixel) = SubpixelBin::new(baseline);
            let fade = (self.cue_opacity(scene, row.cue) * 256.0).round() as u32;
            let cue = &self.playback.cues[row.cue];
            // A departing cue keeps its highlight and lets it dim with the focus.
            let lit_cue = is_active || (!stage && focus > 0.0);
            // The highlight brightens and dims with the focus so a cue change never snaps.
            let level = if stage || self.playback.unsynced {
                1.0
            } else {
                focus
            };
            let effects = scene.motion_time_ms.and_then(|time_ms| {
                let end = cue.end_ms.map_or(f64::INFINITY, |end| end as f64);
                let elapsed = time_ms.min(end) - cue.time_ms as f64;
                let remaining = if time_ms >= end {
                    motion_remaining(time_ms - end, self.scroll_duration_ms)
                } else {
                    1.0
                };
                (elapsed >= 0.0 && remaining > 0.0).then_some((elapsed, remaining))
            });
            for Glyph {
                layout,
                physical: glyph,
                offset_ms,
                lift_duration_ms,
                sweep,
                glow_ms,
                letter_glow,
            } in &row.glyphs
            {
                let scaled;
                let glyph = if scale == 1.0 {
                    glyph
                } else {
                    scaled = layout.physical((x_origin, row.baseline * scale), scale);
                    &scaled
                };
                let (elapsed, remaining) = effects.unwrap_or((f64::NEG_INFINITY, 0.0));
                let highlighted_through = if is_active {
                    scene.highlighted_through_ms
                } else if effects.is_some() {
                    cue.highlighted_through(elapsed)
                } else {
                    i64::MIN
                };
                let (ink, swipe, lit) = match (lit_cue && effects.is_some() || is_active, sweep) {
                    (true, Some(sweep)) => {
                        let progress =
                            sweep_progress(elapsed, *offset_ms, sweep.lead_ms, sweep.duration_ms);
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
                            (inactive, Some((Some(sweep), front)), 0.0)
                        } else {
                            (inactive, None, 0.0)
                        }
                    }
                    (true, None) if *offset_ms <= highlighted_through => (active, None, 1.0),
                    _ if self.playback.unsynced => (active, None, 1.0),
                    _ => (inactive, None, 0.0),
                };
                let (ink, swipe) = if level < 1.0 && (lit > 0.0 || swipe.is_some()) {
                    (inactive, Some(swipe.unwrap_or((None, 1.0))))
                } else {
                    (ink, swipe)
                };
                let lift = lift_progress(elapsed, *offset_ms, *lift_duration_ms, self.lift_easing);
                let lift_px = self.lift_distance * f64::from(lift * remaining * scale);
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
                let glow = f64::from(glow_progress(elapsed, *offset_ms, *glow_ms) * remaining)
                    * f64::from(active.a())
                    / 255.0;
                let ink_opacity = u32::from(ink.a());
                let blend = |dx, dy, src: Color| {
                    let x = (glyph.x + dx) as usize;
                    let y = (y + glyph.y + dy) as usize;
                    if x < width && y < self.viewport.height as usize && src.a() != 0 {
                        let (src, opacity, lit) = if let Some((sweep, front)) = swipe {
                            let lit = match sweep {
                                None => front,
                                Some(sweep) if sweep.whole_span => front,
                                Some(sweep) => {
                                    let local = if sweep.advance == 0.0 {
                                        0.0
                                    } else {
                                        ((x as f32 + 0.5 - x_origin - sweep.x * scale)
                                            / (sweep.advance * scale))
                                            .clamp(0.0, 1.0)
                                    };
                                    (front - local * sweep.cluster_chars).clamp(0.0, 1.0)
                                }
                            };
                            let weight = (lit * level * 256.0).round() as u32;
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
                        let alpha = ((u32::from(src.a()) * opacity + 127) / 255 * fade + 128) >> 8;
                        if alpha == 0 {
                            return;
                        }
                        if glow > 0.0 {
                            let halo_coverage = if *letter_glow { lit } else { 1.0 };
                            let halo_alpha = (f64::from(src.a())
                                * glow
                                * f64::from(halo_coverage)
                                * f64::from(fade)
                                / 256.0
                                * 0.09)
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

fn cue_scale(focus: f32) -> f32 {
    INACTIVE_SCALE + (1.0 - INACTIVE_SCALE) * focus
}

fn scroll_motions(cues: &[Keyframe], theme: &Theme, playback: &Playback) -> Vec<ScrollMotion> {
    let mut motions: Vec<ScrollMotion> = Vec::with_capacity(cues.len());
    for (time_ms, target_index) in playback.scroll_triggers(theme) {
        let target = cues[target_index].target;
        let duration_ms = f64::from(theme.scroll_duration_ms);
        let state = motions.last().map_or((cues[0].target, 0.0), |previous| {
            previous.spring.sample(time_ms as f64)
        });
        motions.push(ScrollMotion {
            time_ms,
            target_cue: target_index,
            spring: Spring::new(time_ms as f64, duration_ms, target, state),
        });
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
        assert!(renderer.playback.cues[0].syllable_offsets.is_empty());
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
        // The furthest line trails the lead by the full stagger before it settles.
        let settled = renderer.scene_at(Duration::from_millis(2_400));
        assert!(settled.scroll_time_ms.is_none());
        assert_eq!(settled.scroll, renderer.cues[2].target as f32);
        assert_eq!(
            renderer.next_update(Duration::from_millis(1_599)),
            Some(Duration::from_millis(1_600))
        );
    }

    fn five_lines() -> Timeline {
        Timeline::parse("[00:00]One\n[00:01]Two\n[00:02]Three\n[00:03]Four\n[00:04]Five")
    }

    #[test]
    fn scroll_cascades_past_the_outgoing_line_and_settles_together() {
        let timeline = five_lines();
        let staggered = Renderer::new(&timeline, THEME_VIEWPORT, &Theme::default(), []).unwrap();
        let together = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                scroll_stagger_ms: 0,
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        let during = Duration::from_millis(1_100);
        let (scene, flat) = (staggered.scene_at(during), together.scene_at(during));
        for cue in 0..5 {
            assert_eq!(together.cue_scroll(flat, cue), flat.scroll);
        }
        // The outgoing line leads, and each line past it trails a little further.
        assert_eq!(staggered.cue_scroll(scene, 0), flat.scroll);
        let lag = |cue| flat.scroll - staggered.cue_scroll(scene, cue);
        assert!(lag(1) > 0.0 && lag(2) > lag(1) && lag(3) > lag(2));
        // The trailing lines keep frames coming after the lead lands.
        let trailing = Duration::from_millis(1_700);
        assert!(together.scene_at(trailing).scroll_time_ms.is_none());
        assert_eq!(staggered.next_update(trailing), Some(trailing));
        let settled = staggered.scene_at(Duration::from_millis(1_850));
        assert!(settled.scroll_time_ms.is_none());
        assert_eq!(settled.scroll, staggered.cues[1].target as f32);
    }

    #[test]
    fn active_line_rises_and_distant_lines_fade() {
        let timeline = five_lines();
        let mut styled = Renderer::new(&timeline, THEME_VIEWPORT, &Theme::default(), []).unwrap();
        let mut plain = Renderer::new(
            &timeline,
            THEME_VIEWPORT,
            &Theme {
                active_line_lift_px: 0.0,
                distance_fade: 0.0,
                ..Theme::default()
            },
            [],
        )
        .unwrap();
        let settled = Duration::from_millis(3_900);
        let brightness = |renderer: &mut Renderer, cue| {
            let frame = renderer.frame_at(settled).rgba.to_vec();
            let bounds = renderer.visible_cues().find(|b| b.cue == cue).unwrap();
            let row = THEME_VIEWPORT.width as usize * 4;
            let band = &frame[bounds.y as usize * row..(bounds.y + bounds.height) as usize * row];
            let background = frame[0];
            let ink = band
                .chunks_exact(4)
                .map(|p| u64::from(p[0].saturating_sub(background)));
            (bounds, ink.sum::<u64>())
        };
        let (lifted, _) = brightness(&mut styled, 3);
        let (resting, _) = brightness(&mut plain, 3);
        assert!(styled.line_lift > 0.0);
        assert!((resting.y - lifted.y - styled.line_lift).abs() < 1e-3);
        // Three lines above the focus, the first cue is dimmer but still in place.
        let (faded, dim) = brightness(&mut styled, 0);
        let (full, bright) = brightness(&mut plain, 0);
        assert_eq!(faded.y, full.y);
        assert!(dim * 10 < bright * 9, "{dim} vs {bright}");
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
        assert_eq!(renderer.playback.credits, Some(1));
        assert_eq!(renderer.playback.cues[1].time_ms, 3_000);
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
        assert_eq!(renderer.next_update(at(100)), Some(at(250)));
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
        // Lit text is much brighter than the inactive color's red channel of 0x76.
        let lit = |rgba: &[u8]| rgba.chunks_exact(4).any(|pixel| pixel[0] > 200);
        let frame = renderer.frame_at(at(2133));
        assert_eq!(frame.active_cue, Some(4));
        let pixels = frame.rgba.to_vec();
        let frame = renderer.frame_at(at(2400));
        assert_eq!(frame.active_cue, Some(5));
        assert!(lit(frame.rgba));
        let frame = renderer.frame_at(at(2650));
        assert_eq!(frame.active_cue, None);
        // The departing cue dims over the focus transition instead of snapping.
        assert!(lit(frame.rgba));
        assert!(!lit(renderer.frame_at(at(3200)).rgba));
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
        assert!(before.height >= 2.0 * renderer.line_height * INACTIVE_SCALE - 0.001);

        renderer.frame_at(at(1700));
        let during = renderer
            .visible_cues()
            .find(|bounds| bounds.cue == 1)
            .unwrap();
        assert!(during.y < before.y);
        assert!(during.width > before.width);
        assert_eq!(during.width, renderer.cues[1].width);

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
        assert_eq!(renderer.next_update(at(400)), Some(at(400)));
        assert_eq!(renderer.next_update(at(900)), Some(at(1200)));
        assert_eq!(renderer.next_update(at(1201)), Some(at(1201)));
        // Lines below the new focus follow the scroll after their stagger delay.
        assert_eq!(renderer.next_update(at(1900)), Some(at(1900)));
        assert_eq!(renderer.next_update(at(6000)), None);
        assert!(renderer.frame_at(at(900)).redrawn);
        assert!(!renderer.frame_at(at(901)).redrawn);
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
            renderer.frame_at(at(1300)).rgba,
            still.frame_at(at(1300)).rgba
        );
        assert_eq!(renderer.next_update(at(1300)), None);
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
    fn line_only_single_word_lines_light_up_without_invented_timing() {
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
        assert!(
            renderer
                .rows
                .iter()
                .flat_map(|row| &row.glyphs)
                .all(|glyph| { glyph.lift_duration_ms == 0 && glyph.sweep.is_none() })
        );
        let at = Duration::from_millis;
        assert_eq!(renderer.next_update(at(999)), Some(at(1000)));
        for time in [1000, 1500, 3500] {
            assert_eq!(
                renderer.frame_at(at(time)).rgba,
                still.frame_at(at(time)).rgba
            );
        }
        assert_eq!(renderer.next_update(at(1000)), Some(at(3000)));
    }

    #[test]
    fn line_only_single_word_cues_highlight_at_once_and_idle_until_the_next_cue() {
        let timeline = Timeline::parse(
            "[00:03.66]Yeah\n[00:10.50]Yeah\n[00:15.31]Yeah\n[00:20.35]Yep\n[00:20.55]Two words",
        );
        let viewport = Viewport {
            width: 640,
            height: 480,
        };
        let mut renderer =
            Renderer::new_with_layout(&timeline, viewport, &Theme::default(), [], Layout::Stage)
                .unwrap();
        let at = Duration::from_millis;
        for (start, next) in [(3660, 10500), (10500, 15310), (15310, 20350)] {
            let lit = renderer.frame_at(at(start));
            assert!(
                lit.rgba
                    .chunks_exact(4)
                    .any(|pixel| pixel == [247, 240, 224, 255])
            );
            assert_eq!(renderer.next_update(at(start)), Some(at(next)));
            assert!(!renderer.frame_at(at(next - 1)).redrawn);
        }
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
        // The settled check needs the lead to land before the break at 2.65 s.
        let renderer = fixture(&Theme {
            scroll_duration_ms: 250,
            ..Theme::default()
        });
        for next in 3..=5 {
            let scroll = &renderer.scrolls[next];
            let previous = renderer.scrolls[next - 1]
                .spring
                .sample(scroll.time_ms as f64);
            let current = scroll.spring.sample(scroll.time_ms as f64);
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
