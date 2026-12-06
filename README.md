# Arpeggio

Arpeggio renders timed lyrics from UTF-8 LRC files to 1080p60 H.264 MP4. Install
Rust and FFmpeg with the `libx264` encoder. Audio export also needs `ffprobe`.

```sh
cargo install --path .
arpeggio render fixtures/chorus.lrc -o chorus.mp4
arpeggio render fixtures/chorus-syllables.lrc -o syllables.mp4
arpeggio render song.lrc --audio song.flac -o lyrics.mp4
```

A silent export ends two seconds after the last timestamp, rounded up to a 60 fps
frame boundary. With audio, the first audio track determines the duration and
is encoded as AAC. Video duration follows the 60 fps frame grid. Arpeggio reports
malformed lines with their source line numbers and protects existing output files.

LRC title and artist tags are written to the MP4 metadata. A positive
`[offset:...]` brings cues forward by that many milliseconds. Lyrics at the
same time are highlighted together. A timestamp with no text clears the
highlight unless there are also lyrics at that time.

Lyrics are left-aligned. Enhanced LRC uses inline timestamps such as
`[00:01.40]<00:01.40>Fol<00:01.56>low`. The line comes into focus at its
bracketed timestamp, and each syllable lights up at its inline timestamp.

## WASM binding

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
./scripts/build-web.sh
```

The build writes the browser bundle to `web/pkg`. Pass your app's playback
time to the binding to paint to its canvas.

```js
import init, { CanvasRenderer } from "./pkg/arpeggio.js";

await init();
const lyrics = new CanvasRenderer(canvas, 960, 540, lrcText, themeJson);
const activeCue = lyrics.paint(playbackTimeMs);
```

The theme JSON and a final argument containing an array of font
`Uint8Array`s are optional. Use `timelineJson()` to build accessible seek
controls. After painting, `visibleCueBounds()` returns packed
`[cueIndex, x, y, width, height]` bounds in canvas pixels.
`nextUpdateMs(time)` returns the current time during motion, the
next timestamp during a still frame, or `undefined` when there is no further
update. Reuse the renderer across frames and call `free()` when replacing it.

## Browser component

Serve `arpeggio-lyrics.js` and the generated `pkg/` directory together. Importing
the module registers `<arpeggio-lyrics>` and exports `ArpeggioLyricsElement` and
the asynchronous `parseLrc(text)` helper.

```html
<audio id="song" src="song.mp3" controls></audio>
<arpeggio-lyrics id="lyrics" source="#song" style="height: 20rem"></arpeggio-lyrics>
<script type="module">
  import { parseLrc } from "./arpeggio-lyrics.js";

  const view = document.getElementById("lyrics");
  const response = await fetch("./song.lrc");
  view.lyrics = (await parseLrc(await response.text())).lyrics;
  view.theme = { active_color: "#f4f3ff", focus_position: 0.43 };
</script>
```

Assign an array directly to use your own parser. Each line has `text`, an integer
`startMs`, and optional `endMs` and `syllables`. Each syllable has a UTF-8 byte index
`byteStart` in the line and an `offsetMs` from its cue start. Simultaneous lines
form one cue and share any explicit end. A cue with only blank text clears the
highlight. Assign `[]` to clear the song or `null` to make the view idle. Replace
the array or theme object when changing it.

Set `source` to a selector or an audio or video element. Selectors resolve in the
element's DOM root when it connects or the property is assigned. Read the resolved
element through `mediaElement`. To use your own clock, leave `source` unset and
assign `currentTime` in seconds and `playing` in your playback loop. Each time
assignment is sampled as supplied. The `source`, `layout`, `current-time`, and
`playing` attributes set their corresponding properties. A bound media element
supplies both clock values.

Use `layout="stage"` for an overlay. Set the video's wrapper to `position: relative`
and the lyrics element to `position: absolute; inset: 0`. Stage shows the active
cue on a transparent canvas. A cue ends at the next cue or its explicit `endMs`,
whichever comes first. A final stage cue without an explicit end clears two seconds
after its last lyric timestamp. In the default `scroll` layout, visible cues follow
the clock with the theme's scroll motion.

- `theme` takes a partial [theme](#theme) object. Set it to `null` to restore the
  defaults. Pass extra font files as `Uint8Array` values in `fonts`.
- `host` accepts `isVisible()`, `seek(timeS)`, and `onStageLayout(box)` overrides.
  A cue button seeks the bound media or sets the manual clock by default.
- The read-only `renderer` exposes `activeCue`, `visibleCueBounds()`, `stageBox`,
  and `relayout()`. Bounds use element-local CSS pixels. Cue indices identify
  groups in chronological order. `relayout()` requests a viewport and frame update.
- `arpeggio:lyrics-loaded` reports `{ lineCount, syncType }` with `none`, `line`,
  or `syllable` timing. `arpeggio:line-click` reports `{ timeS }` after the seek.
  `arpeggio:stage-layout` reports `{ box }`, with `null` when the stage clears.
  `arpeggio:error` reports `{ phase, error }` in a microtask. All four events
  bubble across shadow roots. `status` is `idle`, `rendering`, or `error`.

Rust callers can use `Timeline::from_lyrics` and `Renderer::new_with_layout`
for the same structured input and stage rendering.

## Theme

Pass a JSON file with `--theme theme.json`. Omitted fields use the built-in
preset, shown below. Text size is in pixels at 1080p, line spacing is a
multiplier, and focus position is a fraction of the viewport height. A zero
scroll duration switches between cues instantly. Enhanced LRC syllables and
single-word lines in regular LRC rise from their start time over their inferred
duration or `syllable_lift_duration_ms`, whichever is longer. They hold their
position while the cue remains active and settle during the scroll transition.
The lift is measured in pixels at the default text size of 72 at 1080p and
scales with the actual text size. The easing is `ease_out`, `ease_in_out`, or `linear`. Set
`syllable_lift_px` to zero to disable the lift. The web component also disables
the lift when the browser requests reduced motion.

The highlight sweeps through each timed span in reading order. It follows the
span's timing and also works with the lift turned off. A single-word line
with only a start timestamp reaches full brightness within 330 ms.

```json
{
  "font": "Inter Variable",
  "text_size": 72,
  "line_spacing": 1.28,
  "active_color": "#f7f0e0",
  "inactive_color": "#76716a",
  "background": "#191815",
  "focus_position": 0.4,
  "scroll_duration_ms": 250,
  "syllable_lift_px": 3.6,
  "syllable_lift_duration_ms": 1000,
  "syllable_lift_easing": "ease_out"
}
```

Inter Variable is bundled. Use `--font path/to/font.ttf` to add a font and
set the theme's `font` to its family name. Supply fallback font files with
additional `--font` flags when lyrics need glyphs outside the bundled font.

The Rust library accepts a parsed timeline, viewport, theme, and optional
font bytes. `Renderer::frame_at` returns a borrowed RGBA frame at a given
playback time.
