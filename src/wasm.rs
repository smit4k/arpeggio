use std::time::Duration;

use js_sys::{Array, Uint8Array, Uint8ClampedArray};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use crate::{Cue, Diagnostic, Renderer, Theme, Timeline, Viewport};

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
        let timeline = Timeline::parse(lrc);
        let theme = match theme_json {
            Some(json) => serde_json::from_str(&json).map_err(js_error)?,
            None => Theme::default(),
        };
        let fonts = fonts.map_or(Ok(Vec::new()), |fonts| {
            fonts
                .iter()
                .map(|font| {
                    font.dyn_into::<Uint8Array>()
                        .map(|bytes| bytes.to_vec())
                        .map_err(|_| js_error("fonts must be Uint8Array values"))
                })
                .collect::<Result<Vec<_>, _>>()
        })?;
        let renderer = Renderer::new(&timeline, Viewport { width, height }, &theme, fonts)
            .map_err(js_error)?;
        let context = canvas
            .get_context("2d")?
            .ok_or_else(|| js_error("could not open a 2D canvas context"))?
            .dyn_into::<CanvasRenderingContext2d>()?;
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

    /// Returns the current time while scrolling, the next update time otherwise, or undefined.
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
        }
        serde_json::to_string(&Song {
            title: self.timeline.title.as_deref(),
            artist: self.timeline.artist.as_deref(),
            cues: self.timeline.cues(),
            diagnostics: &self.timeline.diagnostics,
        })
        .map_err(js_error)
    }
}

fn playback_time(ms: f64) -> Result<Duration, JsValue> {
    Duration::try_from_secs_f64(ms / 1_000.0).map_err(js_error)
}

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsError::new(&error.to_string()).into()
}
