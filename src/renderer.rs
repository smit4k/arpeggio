use std::time::Duration;

use cosmic_text::{
    Align, Attrs, Buffer, Color, Family, FeatureTag, FontFeatures, FontSystem, Metrics,
    PhysicalGlyph, Shaping, SubpixelBin, SwashCache, Weight, Wrap, fontdb,
};
use thiserror::Error;

use crate::{Theme, Timeline, lrc::LYRIC_TAIL_MS};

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
    /// Row-major RGBA bytes. Scroll frames are opaque and stage frames use straight alpha.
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
    colors: [Color; 3],
    focus: f32,
    line_height: f32,
    scroll_duration_ms: f64,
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
}

struct Keyframe {
    time_ms: i64,
    end_ms: Option<i64>,
    active: bool,
    top: f32,
    bottom: f32,
    width: f32,
    syllable_offsets: Vec<i64>,
    start: f64,
    target: f64,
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

    fn motion(&self, time_ms: f64, duration_ms: f64) -> (f64, f64) {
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
        if !(1..=8192).contains(&viewport.width) || !(1..=8192).contains(&viewport.height) {
            return Err(RenderError::Viewport);
        }
        for (name, value, range) in [
            ("text_size", theme.text_size, 1.0..=256.0),
            ("line_spacing", theme.line_spacing, 1.0..=4.0),
            ("focus_position", theme.focus_position, 0.0..=1.0),
        ] {
            if !range.contains(&value) {
                return Err(RenderError::Theme(name));
            }
        }
        let colors = [
            color(&theme.background).ok_or(RenderError::Theme("background"))?,
            color(&theme.inactive_color).ok_or(RenderError::Theme("inactive_color"))?,
            color(&theme.active_color).ok_or(RenderError::Theme("active_color"))?,
        ];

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
        let mut cues: Vec<Keyframe> = Vec::with_capacity(timeline.cues().len());
        let mut top = 0.0;
        for (index, cue) in timeline.cues().iter().enumerate() {
            let group_top = top;
            let mut group_width = 0.0_f32;
            let mut syllable_offsets = Vec::new();
            for (line_index, text) in cue.lines.iter().enumerate() {
                let spans = timeline.syllables(index, line_index);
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
                buffer.set_text(text, line_attrs, Shaping::Advanced, Some(Align::Left));
                buffer.shape_until_scroll(&mut fonts, false);
                let mut bottom: f32 = 0.0;
                for line in buffer.layout_runs() {
                    group_width = group_width.max(line.line_w);
                    let glyphs = line
                        .glyphs
                        .iter()
                        .map(|glyph| {
                            let next = spans.partition_point(|span| span.byte_start <= glyph.start);
                            let offset_ms =
                                spans[..next].last().map_or(i64::MIN, |span| span.offset_ms);
                            Glyph {
                                physical: glyph
                                    .physical((width * 0.1, line.line_y - line.line_top), 1.0),
                                offset_ms,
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
            let (start, speed) = cues.last().map_or((target, 0.0), |prev| {
                prev.motion(cue.time_ms as f64, duration)
            });
            let max_slope = 3.0 * (target - start).max(0.0);
            // Carry momentum through rapid cues while keeping the new target free of overshoot.
            let slope = if speed > 0.0 {
                (speed * duration).min(max_slope)
            } else {
                max_slope
            };
            syllable_offsets.sort_unstable();
            syllable_offsets.dedup();
            let end_ms = timeline.end_ms(index).or_else(|| {
                (layout == Layout::Stage && index + 1 == timeline.cues().len())
                    .then(|| timeline.last_lyric_timestamp(index) + LYRIC_TAIL_MS)
            });
            cues.push(Keyframe {
                time_ms: cue.time_ms,
                end_ms,
                active: !cue.lines.is_empty(),
                top: group_top,
                bottom: top,
                width: group_width.min(width * 0.8),
                syllable_offsets,
                start,
                target,
                slope,
            });
            top += size * 0.24;
        }

        Ok(Self {
            viewport,
            layout,
            pixels: vec![[0; 4]; (viewport.width * viewport.height) as usize],
            fonts,
            glyph_cache: SwashCache::new(),
            rows,
            cues,
            colors,
            focus: height * theme.focus_position,
            line_height,
            scroll_duration_ms: duration,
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
            active_cue: scene.active_cue,
            redrawn,
        }
    }

    /// Visible lyric hit areas in viewport pixels. Instrumental breaks have no hit area.
    pub fn visible_cues(&self) -> impl Iterator<Item = CueBounds> + '_ {
        self.last_frame.into_iter().flat_map(move |scene| {
            let offset = self.focus - scene.scroll;
            let height = self.viewport.height as f32;
            let range = match self.layout {
                Layout::Stage => scene.active_cue.map_or(0..0, |cue| cue..cue + 1),
                Layout::Scroll => {
                    let first = self.cues.partition_point(|cue| cue.bottom + offset <= 0.0);
                    let last = self.cues.partition_point(|cue| cue.top + offset < height);
                    first..last
                }
            };
            range.filter_map(move |index| {
                let cue = &self.cues[index];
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

    /// Returns the current time during a scroll, or the next timestamp that changes the scene.
    /// Returns `None` when the frame will stay static for the rest of playback.
    pub fn next_update(&self, time: Duration) -> Option<Duration> {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        let next = self.next_cue(time_ms);
        let mut update_ms = self.cues.get(next).map(|cue| cue.time_ms);
        if let Some(current) = next.checked_sub(1) {
            let cue = &self.cues[current];
            let elapsed = time_ms - cue.time_ms as f64;
            if cue.start != cue.target && elapsed < self.scroll_duration_ms {
                return Some(time);
            }
            if cue.active_at(time_ms) {
                let syllable = cue
                    .syllable_offsets
                    .get(cue.next_syllable(elapsed))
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

    fn scene_at(&self, time: Duration) -> Scene {
        let time_ms = time.as_nanos() as f64 / 1_000_000.0;
        let next = self.next_cue(time_ms);
        let blank = |scroll| Scene {
            active_cue: None,
            scroll,
            highlighted_through_ms: i64::MIN,
        };
        if next == 0 {
            return blank(match self.layout {
                Layout::Scroll => self.cues.first().map_or(0.0, |cue| cue.target as f32),
                Layout::Stage => 0.0,
            });
        }
        let cue = &self.cues[next - 1];
        if !cue.active_at(time_ms) {
            return blank(match self.layout {
                Layout::Scroll => cue.motion(time_ms, self.scroll_duration_ms).0 as f32,
                Layout::Stage => 0.0,
            });
        }
        let elapsed = time_ms - cue.time_ms as f64;
        let next_syllable = cue.next_syllable(elapsed);
        Scene {
            active_cue: Some(next - 1),
            scroll: cue.motion(time_ms, self.scroll_duration_ms).0 as f32,
            highlighted_through_ms: cue.syllable_offsets[..next_syllable]
                .last()
                .copied()
                .unwrap_or(i64::MIN),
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

        let offset = self.focus - scene.scroll;
        // Leave room for glyphs that extend beyond their layout row.
        let first = self
            .rows
            .partition_point(|row| row.top + 2.0 * self.line_height < -offset);
        let last_top = self.viewport.height as f32 - offset + self.line_height;
        let width = self.viewport.width as usize;
        for row in self.rows[first..]
            .iter()
            .take_while(|row| row.top < last_top)
        {
            let is_active = scene.active_cue == Some(row.cue);
            if stage && !is_active {
                continue;
            }
            let (y, subpixel) = SubpixelBin::new(row.top + offset);
            for Glyph {
                physical: glyph,
                offset_ms,
            } in &row.glyphs
            {
                let ink = if is_active && *offset_ms <= scene.highlighted_through_ms {
                    active
                } else {
                    inactive
                };
                let mut key = glyph.cache_key;
                key.y_bin = subpixel;
                self.glyph_cache
                    .with_pixels(&mut self.fonts, key, ink, |dx, dy, src| {
                        let x = (glyph.x + dx) as usize;
                        let y = (y + glyph.y + dy) as usize;
                        if x < width && y < self.viewport.height as usize && src.a() != 0 {
                            let dst = &mut self.pixels[y * width + x];
                            let alpha = u32::from(src.a());
                            if stage {
                                let ink = alpha * 255;
                                let behind = u32::from(dst[3]) * (255 - alpha);
                                let total = ink + behind;
                                for (dst, src) in dst[..3].iter_mut().zip(src.as_rgba()) {
                                    *dst = ((u32::from(src) * ink
                                        + u32::from(*dst) * behind
                                        + total / 2)
                                        / total) as u8;
                                }
                                dst[3] = ((total + 127) / 255) as u8;
                            } else {
                                for (dst, src) in dst[..3].iter_mut().zip(src.as_rgba()) {
                                    *dst = ((u32::from(src) * alpha
                                        + u32::from(*dst) * (255 - alpha)
                                        + 127)
                                        / 255) as u8;
                                }
                            }
                        }
                    });
            }
        }
    }
}

fn color(hex: &str) -> Option<Color> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some(Color::rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Lyric, Syllable};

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
        assert_eq!(renderer.next_update(at(500)), Some(at(2_800)));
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
    fn inline_timing_changes_highlight_without_scrolling() {
        let timeline = Timeline::parse(include_str!("../fixtures/chorus-syllables.lrc"));
        assert!(timeline.diagnostics.is_empty());
        let mut renderer = Renderer::new(
            &timeline,
            Viewport {
                width: 640,
                height: 360,
            },
            &Theme::default(),
            [],
        )
        .unwrap();
        let at = Duration::from_millis;
        assert_eq!(renderer.next_update(at(649)), Some(at(650)));
        let before = renderer.frame_at(at(649)).rgba.to_vec();
        let count_active = |rgba: &[u8]| {
            rgba.chunks_exact(4)
                .filter(|pixel| *pixel == [247, 240, 224, 255])
                .count()
        };
        assert!(count_active(&before) > 0);
        let next = renderer.frame_at(at(650));
        assert_eq!(next.active_cue, Some(0));
        assert!(count_active(next.rgba) > count_active(&before));
        assert_eq!(
            renderer.scene_at(at(649)).scroll,
            renderer.scene_at(at(650)).scroll
        );
        assert_eq!(renderer.frame_at(at(649)).rgba, before);
    }

    #[test]
    fn fast_cues_preserve_momentum_and_settle_at_the_latest_target() {
        let renderer = fixture(&Theme::default());
        for next in 3..=5 {
            let cue = &renderer.cues[next];
            let duration = renderer.scroll_duration_ms;
            let previous = renderer.cues[next - 1].motion(cue.time_ms as f64, duration);
            let current = cue.motion(cue.time_ms as f64, duration);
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
