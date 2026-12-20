use std::time::Duration;

use js_sys::{Array, Function, Uint8Array, Uint8ClampedArray};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use crate::{
    Cue, Diagnostic, Layout, Lyric, LyricFormat, Renderer, Theme, Timeline, Viewport,
    playback::{
        INACTIVE_SCALE, Playback, STAGGER_LINES, Spring, distance_opacity, focus_duration,
        glow_progress, lift_progress, motion_remaining, stagger_delay, sweep_progress,
    },
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UntimedLyric {
    text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum LyricsInput {
    Timed(Vec<Lyric>),
    Untimed(Vec<UntimedLyric>),
}

/// Paints shared Rust lyric frames to a canvas using a clock supplied by the caller.
#[wasm_bindgen]
pub struct CanvasRenderer {
    renderer: Renderer,
    timeline: Timeline,
    context: CanvasRenderingContext2d,
    image: ImageData,
    pixels: Uint8ClampedArray,
    needs_paint: bool,
}

#[wasm_bindgen]
impl CanvasRenderer {
    /// Owns the canvas backing size. Recreate it when the viewport, lyrics, or theme changes.
    #[wasm_bindgen(constructor)]
    pub fn new(
        canvas: HtmlCanvasElement,
        width: u32,
        height: u32,
        lrc: &str,
        theme_json: Option<String>,
        fonts: Option<Array>,
    ) -> Result<CanvasRenderer, JsValue> {
        Self::with_timeline(
            canvas,
            Viewport { width, height },
            Timeline::parse(lrc),
            Layout::Scroll,
            theme_json,
            fonts,
            None,
        )
    }

    /// Builds a scroll or stage renderer from a JSON array of timed or untimed lines.
    #[wasm_bindgen(js_name = fromLyrics)]
    #[expect(
        clippy::too_many_arguments,
        reason = "Keep the existing JS arguments and append optional inputs"
    )]
    pub fn from_lyrics(
        canvas: HtmlCanvasElement,
        width: u32,
        height: u32,
        lyrics_json: &str,
        layout: &str,
        theme_json: Option<String>,
        fonts: Option<Array>,
        songwriters: Option<String>,
        scroll_duration: Option<Function>,
    ) -> Result<CanvasRenderer, JsValue> {
        let timeline = structured_timeline(lyrics_json, songwriters)?;
        let layout = parse_layout(layout)?;
        Self::with_timeline(
            canvas,
            Viewport { width, height },
            timeline,
            layout,
            theme_json,
            fonts,
            scroll_duration,
        )
    }

    /// Paints at an absolute playback time in milliseconds and returns the active cue index.
    pub fn paint(&mut self, time_ms: f64) -> Result<Option<usize>, JsValue> {
        let frame = self.renderer.frame_at(playback_time(time_ms)?);
        self.needs_paint |= frame.redrawn;
        if self.needs_paint {
            self.pixels.copy_from(frame.rgba);
            self.context.put_image_data(&self.image, 0.0, 0.0)?;
            self.needs_paint = false;
        }
        Ok(frame.active_cue)
    }

    /// Returns packed `[cue, x, y, width, height]` bounds in canvas pixels after painting.
    #[wasm_bindgen(js_name = visibleCueBounds)]
    pub fn visible_cue_bounds(&self) -> Vec<f32> {
        self.renderer
            .visible_cues()
            .flat_map(|bounds| {
                [
                    bounds.cue as f32,
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                ]
            })
            .collect()
    }

    /// Returns `[x, y, width, height]` in canvas pixels, or an empty array.
    #[wasm_bindgen(js_name = stageBox)]
    pub fn stage_box(&self) -> Vec<f32> {
        self.renderer.stage_box().map_or_else(Vec::new, |bounds| {
            vec![bounds.x, bounds.y, bounds.width, bounds.height]
        })
    }

    /// Returns the label for the optional songwriter credits cue.
    #[wasm_bindgen(js_name = creditsLabel)]
    pub fn credits_label(&self) -> Option<String> {
        self.renderer
            .has_credits()
            .then(|| self.timeline.credits_label())
            .flatten()
    }

    /// Returns the current time during motion, the next update time otherwise, or undefined.
    #[wasm_bindgen(js_name = nextUpdateMs)]
    pub fn next_update_ms(&self, time_ms: f64) -> Result<Option<f64>, JsValue> {
        let time = playback_time(time_ms)?;
        Ok(self.renderer.next_update(time).map(|update| {
            if update == time {
                time_ms
            } else {
                update.as_millis() as f64
            }
        }))
    }

    /// Returns cue text and source diagnostics for a host's accessible controls.
    #[wasm_bindgen(js_name = timelineJson)]
    pub fn timeline_json(&self) -> Result<String, JsValue> {
        #[derive(Serialize)]
        struct Song<'a> {
            title: Option<&'a str>,
            artist: Option<&'a str>,
            cues: &'a [Cue],
            diagnostics: &'a [Diagnostic],
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            unsynced: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            credits: Option<String>,
        }
        serde_json::to_string(&Song {
            title: self.timeline.title.as_deref(),
            artist: self.timeline.artist.as_deref(),
            cues: self.timeline.cues(),
            diagnostics: &self.timeline.diagnostics,
            unsynced: self.timeline.is_unsynced(),
            credits: self.credits_label(),
        })
        .map_err(js_error)
    }
}

impl CanvasRenderer {
    fn with_timeline(
        canvas: HtmlCanvasElement,
        viewport: Viewport,
        timeline: Timeline,
        layout: Layout,
        theme_json: Option<String>,
        fonts: Option<Array>,
        scroll_duration: Option<Function>,
    ) -> Result<Self, JsValue> {
        let theme = match theme_json {
            Some(json) => serde_json::from_str(&json).map_err(theme_error)?,
            None => Theme::default(),
        };
        let fonts = fonts.map_or(Ok(Vec::new()), |fonts| {
            fonts
                .iter()
                .map(|font| {
                    font.dyn_into::<Uint8Array>()
                        .map(|bytes| bytes.to_vec())
                        .map_err(|_| theme_error("fonts must be Uint8Array values"))
                })
                .collect::<Result<Vec<_>, _>>()
        })?;
        let duration_for_distance = scroll_duration.as_ref().map(|function| {
            move |distance: usize| {
                let duration = function
                    .call1(&JsValue::UNDEFINED, &JsValue::from_f64(distance as f64))
                    .ok()?
                    .as_f64()?;
                (0.0..=f64::from(u32::MAX))
                    .contains(&duration)
                    .then(|| duration.round() as u32)
            }
        });
        let renderer = Renderer::with_scroll_duration(
            &timeline,
            viewport,
            &theme,
            fonts,
            layout,
            duration_for_distance
                .as_ref()
                .map(|resolve| resolve as &dyn Fn(usize) -> Option<u32>),
        )
        .map_err(|error| match error {
            crate::RenderError::Viewport => js_error(error),
            _ => theme_error(error),
        })?;
        let context = canvas
            .get_context("2d")?
            .ok_or_else(|| js_error("could not open a 2D canvas context"))?
            .dyn_into::<CanvasRenderingContext2d>()?;
        let Viewport { width, height } = viewport;
        let pixels = Uint8ClampedArray::new_with_length(width * height * 4);
        let image = ImageData::new_with_js_u8_clamped_array_and_sh(&pixels, width, height)?;
        if canvas.width() != width {
            canvas.set_width(width);
        }
        if canvas.height() != height {
            canvas.set_height(height);
        }

        Ok(Self {
            renderer,
            timeline,
            context,
            image,
            pixels,
            needs_paint: true,
        })
    }
}

/// Normalized lyric cues and absolute-time state for views that do their own text layout.
#[wasm_bindgen]
pub struct PlaybackTimeline {
    timeline: Timeline,
    playback: Playback,
    credits: Option<Cue>,
    theme: Theme,
    scrolls: Vec<(i64, usize)>,
    /// Recent scroll motions, oldest first, so trailing lines can replay them after a delay.
    springs: Vec<Spring>,
}

#[wasm_bindgen]
impl PlaybackTimeline {
    #[wasm_bindgen(constructor)]
    pub fn new(
        lyrics_json: &str,
        layout: &str,
        theme_json: Option<String>,
        songwriters: Option<String>,
    ) -> Result<PlaybackTimeline, JsValue> {
        let timeline = structured_timeline(lyrics_json, songwriters)?;
        let layout = parse_layout(layout)?;
        let theme: Theme = theme_json.map_or(Ok(Theme::default()), |json| {
            serde_json::from_str(&json).map_err(theme_error)
        })?;
        theme.validate().map_err(theme_error)?;
        let credits = Playback::credits_cue(&timeline, layout, &theme);
        let playback = Playback::new(&timeline, layout, &theme, credits.as_ref());
        let scrolls = if layout == Layout::Scroll && !playback.unsynced {
            playback.scroll_triggers(&theme)
        } else {
            Vec::new()
        };
        Ok(Self {
            timeline,
            playback,
            credits,
            theme,
            scrolls,
            springs: Vec::new(),
        })
    }

    #[wasm_bindgen(js_name = creditsLabel)]
    pub fn credits_label(&self) -> Option<String> {
        self.credits.as_ref().map(|cue| cue.lines[0].clone())
    }

    /// Text runs contain complete Unicode text and the timing used by both renderers.
    #[wasm_bindgen(js_name = timelineJson)]
    pub fn timeline_json(&self) -> Result<String, JsValue> {
        #[derive(Serialize)]
        struct TextRun<'a> {
            text: &'a str,
            offset_ms: Option<i64>,
            highlight_ms: i64,
            lead_ms: i64,
            lift_ms: i64,
            whole_span: bool,
        }
        #[derive(Serialize)]
        struct ViewCue<'a> {
            time_ms: i64,
            end_ms: Option<i64>,
            lines: &'a [String],
            runs: Vec<Vec<TextRun<'a>>>,
            credits: bool,
        }
        #[derive(Serialize)]
        struct View<'a> {
            cues: Vec<ViewCue<'a>>,
            unsynced: bool,
            theme: &'a Theme,
            inactive_scale: f32,
        }
        let cues = self
            .timeline
            .cues()
            .iter()
            .chain(self.credits.as_ref())
            .zip(&self.playback.cues)
            .enumerate()
            .map(|(index, (cue, timing))| {
                let runs = timing
                    .lines
                    .iter()
                    .zip(&cue.lines)
                    .map(|(runs, text)| {
                        runs.iter()
                            .map(|run| TextRun {
                                text: &text[run.bytes.clone()],
                                offset_ms: (run.offset_ms != i64::MIN).then_some(run.offset_ms),
                                highlight_ms: run.highlight_ms,
                                lead_ms: run.lead_ms,
                                lift_ms: run.lift_ms,
                                whole_span: run.whole_span,
                            })
                            .collect()
                    })
                    .collect();
                ViewCue {
                    time_ms: cue.time_ms,
                    end_ms: timing.end_ms,
                    lines: &cue.lines,
                    runs,
                    credits: Some(index) == self.playback.credits,
                }
            })
            .collect();
        serde_json::to_string(&View {
            cues,
            unsynced: self.playback.unsynced,
            theme: &self.theme,
            inactive_scale: INACTIVE_SCALE,
        })
        .map_err(js_error)
    }

    /// Returns the active cue (-1 for none), scroll position, next update (infinity when
    /// idle), current cue (-1 before the first cue), then [highlight, lift, glow] per active run.
    #[wasm_bindgen(js_name = stateAt)]
    pub fn state_at(&self, time_ms: f64) -> Result<Vec<f64>, JsValue> {
        let time_ms = playback_time(time_ms)?.as_nanos() as f64 / 1_000_000.0;
        let current = self.playback.current(time_ms);
        let active = self.playback.active(current, time_ms);
        let next = current.map_or(0, |index| index + 1);
        let next_scroll = self
            .scrolls
            .partition_point(|&(start, _)| start as f64 <= time_ms);
        let mut update = if self.playback.unsynced {
            f64::INFINITY
        } else {
            self.playback
                .cues
                .get(next)
                .map_or(f64::INFINITY, |cue| cue.time_ms as f64)
        };
        let position = if self.playback.unsynced {
            let position = self.playback.passive_position(time_ms);
            if self.playback.passive_scroll_ms.is_some()
                && position < self.playback.cues.len().saturating_sub(1) as f64
            {
                update = time_ms;
            }
            position
        } else {
            if let Some(&(start, _)) = self.scrolls.get(next_scroll) {
                update = update.min(start as f64);
            }
            next_scroll
                .checked_sub(1)
                .map_or(0.0, |i| self.scrolls[i].1 as f64)
        };
        let index = |index: Option<usize>| index.map_or(-1.0, |index| index as f64);
        let mut state = vec![index(active), position, update, index(current)];
        if let Some(active) = active {
            let cue = &self.playback.cues[active];
            let elapsed = time_ms - cue.time_ms as f64;
            if let Some(end) = cue.end_ms {
                update = update.min(end as f64);
            }
            let highlighted_through = cue.highlighted_through(elapsed);
            for run in cue.lines.iter().flatten() {
                let (highlight, lift, glow) = (
                    if run.highlight_ms > 0 {
                        sweep_progress(elapsed, run.offset_ms, run.lead_ms, run.highlight_ms)
                    } else if run.offset_ms <= highlighted_through {
                        1.0
                    } else {
                        0.0
                    },
                    lift_progress(
                        elapsed,
                        run.offset_ms,
                        run.lift_ms,
                        self.theme.syllable_lift_easing,
                    ),
                    glow_progress(elapsed, run.offset_ms, run.glow_ms),
                );
                if let Some((start, end)) = run.motion_window(cue.time_ms, cue.end_ms)
                    && time_ms < end as f64
                {
                    update = update.min(time_ms.max(start as f64));
                }
                state.extend([f64::from(highlight), f64::from(lift), f64::from(glow)]);
            }
            if let Some(next) = cue.next_syllable(elapsed) {
                update = update.min(next as f64);
            }
            state[2] = update;
        }
        Ok(state)
    }

    #[wasm_bindgen(js_name = setScrollTarget)]
    pub fn set_scroll_target(&mut self, now: f64, target: f64, duration_ms: f64) {
        let state = self
            .spring_at(now)
            .map_or((target, 0.0), |spring| spring.sample(now));
        if duration_ms == 0.0 {
            // A jump has no motion for trailing lines to replay.
            self.springs.clear();
        }
        // Keep every motion that a line trailing by the longest delay can still be replaying.
        let horizon = now - duration_ms - self.max_stagger_ms();
        let keep = self
            .springs
            .partition_point(|spring| spring.start_ms() <= horizon)
            .saturating_sub(1);
        self.springs.drain(..keep);
        self.springs
            .push(Spring::new(now, duration_ms, target, state));
    }

    /// Scroll position, in cues, of the motion as it stood at a time. Lines that trail the
    /// motion ask for an earlier time.
    #[wasm_bindgen(js_name = scrollPositionAt)]
    pub fn scroll_position_at(&self, now: f64) -> f64 {
        self.spring_at(now)
            .or(self.springs.first())
            .map_or(0.0, |spring| spring.sample(now).0)
    }

    /// One for forward motion, minus one for backward motion, or zero at rest.
    #[wasm_bindgen(js_name = scrollDirection)]
    pub fn scroll_direction(&self) -> f64 {
        self.springs.last().map_or(0.0, Spring::direction)
    }

    /// Delay in milliseconds before a line this many cues past the lead position follows it.
    #[wasm_bindgen(js_name = staggerDelay)]
    pub fn stagger_delay(&self, lines_behind: f64) -> f64 {
        stagger_delay(self.stagger_ms(), lines_behind)
    }

    #[wasm_bindgen(js_name = maxStaggerDelay)]
    pub fn max_stagger_ms(&self) -> f64 {
        stagger_delay(self.stagger_ms(), STAGGER_LINES)
    }

    /// Opacity of a line this many cues from the focus position.
    #[wasm_bindgen(js_name = distanceOpacity)]
    pub fn distance_opacity(&self, lines: f32) -> f32 {
        distance_opacity(self.theme.distance_fade, lines)
    }

    fn stagger_ms(&self) -> f64 {
        if self.scrolls.is_empty() {
            0.0
        } else {
            f64::from(self.theme.scroll_stagger_ms)
        }
    }

    fn spring_at(&self, now: f64) -> Option<&Spring> {
        let index = self
            .springs
            .partition_point(|spring| spring.start_ms() <= now);
        self.springs[..index].last()
    }

    #[wasm_bindgen(js_name = focusDuration)]
    pub fn focus_duration(&self, duration_ms: f64) -> f64 {
        focus_duration(duration_ms)
    }

    #[wasm_bindgen(js_name = motionRemaining)]
    pub fn motion_remaining(&self, elapsed_ms: f64, duration_ms: f64) -> f32 {
        motion_remaining(elapsed_ms, duration_ms)
    }
}

/// Family and style information for browser loading of the supplied font files.
#[wasm_bindgen(js_name = domFontFaces)]
pub fn dom_font_faces(fonts: Array) -> Result<String, JsValue> {
    use cosmic_text::fontdb::{Database, Style};

    #[derive(Serialize)]
    struct Face<'a> {
        file: usize,
        family: &'a str,
        weight: u16,
        style: &'static str,
    }

    let mut databases = Vec::new();
    for font in fonts.iter() {
        let bytes = font
            .dyn_into::<Uint8Array>()
            .map_err(|_| theme_error("fonts must be Uint8Array values"))?;
        let mut db = Database::new();
        db.load_font_data(bytes.to_vec());
        if db.is_empty() {
            return Err(theme_error("could not load a supplied font"));
        }
        databases.push(db);
    }
    let faces: Vec<_> = databases
        .iter()
        .enumerate()
        .flat_map(|(file, db)| {
            db.faces().flat_map(move |face| {
                face.families.iter().map(move |(family, _)| Face {
                    file,
                    family,
                    weight: face.weight.0,
                    style: match face.style {
                        Style::Normal => "normal",
                        Style::Italic => "italic",
                        Style::Oblique => "oblique",
                    },
                })
            })
        })
        .collect();
    serde_json::to_string(&faces).map_err(js_error)
}

fn structured_timeline(
    lyrics_json: &str,
    songwriters: Option<String>,
) -> Result<Timeline, JsValue> {
    let lyrics = serde_json::from_str(lyrics_json).map_err(lyrics_error)?;
    let mut timeline = match lyrics {
        LyricsInput::Timed(lines) => Timeline::from_lyrics(lines).map_err(lyrics_error)?,
        LyricsInput::Untimed(lines) => {
            Timeline::from_unsynced(lines.into_iter().map(|line| line.text).collect())
        }
    };
    timeline.songwriters = songwriters;
    Ok(timeline)
}

fn parse_layout(layout: &str) -> Result<Layout, JsValue> {
    match layout {
        "scroll" => Ok(Layout::Scroll),
        "stage" => Ok(Layout::Stage),
        _ => Err(js_error("layout must be scroll or stage")),
    }
}

/// Parses LRC without constructing a canvas renderer.
#[wasm_bindgen(js_name = parseLrcJson)]
pub fn parse_lrc_json(source: &str) -> Result<String, JsValue> {
    serialize_lyrics(&Timeline::parse(source))
}

/// Parses the selected lyric format without constructing a canvas renderer.
#[wasm_bindgen(js_name = parseLyricsJson)]
pub fn parse_lyrics_json(source: &str, format: &str) -> Result<String, JsValue> {
    let format = format.parse::<LyricFormat>().map_err(lyrics_error)?;
    let timeline = Timeline::parse_with_format(source, format).map_err(lyrics_error)?;
    serialize_lyrics(&timeline)
}

fn serialize_lyrics(timeline: &Timeline) -> Result<String, JsValue> {
    #[derive(Serialize)]
    struct Song<'a> {
        lyrics: LyricsInput,
        title: Option<&'a str>,
        artist: Option<&'a str>,
        diagnostics: &'a [Diagnostic],
        #[serde(skip_serializing_if = "Option::is_none")]
        songwriters: Option<&'a str>,
    }
    let lyrics = if timeline.is_unsynced() {
        LyricsInput::Untimed(
            timeline
                .cues()
                .iter()
                .flat_map(|cue| cue.lines.iter().cloned())
                .map(|text| UntimedLyric { text })
                .collect(),
        )
    } else {
        let mut lyrics = Vec::new();
        for (index, cue) in timeline.cues().iter().enumerate() {
            if cue.lines.is_empty() {
                lyrics.push(Lyric {
                    text: String::new(),
                    start_ms: cue.time_ms,
                    end_ms: timeline.end_ms(index),
                    syllables: Vec::new(),
                });
            }
            for (line, text) in cue.lines.iter().enumerate() {
                lyrics.push(Lyric {
                    text: text.clone(),
                    start_ms: cue.time_ms,
                    end_ms: timeline.end_ms(index),
                    syllables: timeline.syllables(index, line).to_vec(),
                });
            }
        }
        LyricsInput::Timed(lyrics)
    };
    serde_json::to_string(&Song {
        lyrics,
        title: timeline.title.as_deref(),
        artist: timeline.artist.as_deref(),
        diagnostics: &timeline.diagnostics,
        songwriters: timeline.songwriters.as_deref(),
    })
    .map_err(js_error)
}

fn playback_time(ms: f64) -> Result<Duration, JsValue> {
    Duration::try_from_secs_f64(ms / 1_000.0).map_err(js_error)
}

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsError::new(&error.to_string()).into()
}

fn lyrics_error(error: impl std::fmt::Display) -> JsValue {
    let error = js_sys::Error::new(&error.to_string());
    error.set_name("LyricsError");
    error.into()
}

fn theme_error(error: impl std::fmt::Display) -> JsValue {
    let error = js_sys::Error::new(&error.to_string());
    error.set_name("ThemeError");
    error.into()
}
