use std::time::Duration;

use js_sys::{Array, Function, Uint8Array, Uint8ClampedArray};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use crate::{Cue, Diagnostic, Layout, Lyric, LyricFormat, Renderer, Theme, Timeline, Viewport};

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
        let lyrics = serde_json::from_str(lyrics_json).map_err(lyrics_error)?;
        let mut timeline = match lyrics {
            LyricsInput::Timed(lines) => Timeline::from_lyrics(lines).map_err(lyrics_error)?,
            LyricsInput::Untimed(lines) => {
                Timeline::from_unsynced(lines.into_iter().map(|line| line.text).collect())
            }
        };
        timeline.songwriters = songwriters;
        let layout = match layout {
            "scroll" => Layout::Scroll,
            "stage" => Layout::Stage,
            _ => return Err(js_error("layout must be scroll or stage")),
        };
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
