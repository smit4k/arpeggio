# Arpeggio

Arpeggio renders UTF-8 LRC, plain text, TTML, SRT, and QRC lyrics to 1080p60
H.264 MP4. Install Rust and FFmpeg with the `libx264` encoder. Audio export also
needs `ffprobe`.

```sh
cargo install --path .
arpeggio render fixtures/chorus.lrc -o chorus.mp4
arpeggio render fixtures/chorus-syllables.lrc -o syllables.mp4
arpeggio render fixtures/chorus.ttml -o ttml.mp4
arpeggio render song.lrc --audio song.flac -o lyrics.mp4
```

The CLI picks the format from the file extension and defaults to LRC. Use
`--format lrc|ttml|srt|qrc` to override it. A silent export ends at the final
cue's explicit end, or two seconds after the last lyric timestamp if no end
is supplied. Video duration rounds up to a 60 fps frame boundary. With audio,
the first audio track determines the duration and is encoded as AAC. Arpeggio
reports malformed lines with source line numbers and protects existing output files.

Title and artist tags from LRC and QRC, and the TTML title, are written to the
MP4 metadata. A positive `[offset:...]` brings cues forward by that many
milliseconds. Lyrics at the same time are highlighted together. A timestamp
with no text clears the highlight unless there are also lyrics at that time.
An `[au:...]` tag supplies songwriter credits. To render those credits, set
`hide_credits` to `false` in the theme. For untimed lyrics, the silent export
lasts two seconds by default or one configured interval per line with passive
scrolling enabled.

Lyrics are left-aligned. Enhanced LRC uses inline timestamps such as
`[00:01.40]<00:01.40>Fol<00:01.56>low`. The line comes into focus at its
bracketed timestamp, and each syllable lights up at its inline timestamp.

- **TTML** supports media-time paragraphs and timed spans, parallel containers,
  `begin`, `end`, and `dur`, and Apple Music and AMLL main-vocal lyrics. Supported
  times include clock timestamps and offsets in hours, minutes, seconds, or
  milliseconds. Frame and tick timing, sequential containers, subtitle styling,
  and Apple Music translations, romanizations, background vocals, and ruby
  annotations are outside this subset.
- **SRT** supports multiline captions with explicit start and end times. Common
  formatting tags are removed from the displayed text.
- **QRC** accepts plaintext or decrypted QQ Music XML. A zero line duration
  uses the inferred end. Warnings for wrapped lyrics point to the `LyricContent`
  attribute in the source file.

Imported rows with the same start share the earliest explicit end in the group.
The next cue takes focus at its start. Arpeggio reports overlaps that shorten
an explicit cue. Word sweeps use the next word start or the cue end.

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

Serve `arpeggio-lyrics.js`, `dom-lyrics.js`, and the generated `pkg/` directory together. Importing
the module registers `<arpeggio-lyrics>` and exports `ArpeggioLyricsElement`,
`parseLrc(text)`, and `parseLyrics(text, format)`. Both parse helpers are async.
Pass `lrc`, `ttml`, `srt`, or `qrc` as the format. The result includes the lyrics,
song metadata, and source diagnostics.

```html
<audio id="song" src="song.mp3" controls></audio>
<arpeggio-lyrics id="lyrics" source="#song" style="height: 20rem"></arpeggio-lyrics>
<script type="module">
  import { parseLyrics } from "./arpeggio-lyrics.js";

  const view = document.getElementById("lyrics");
  const response = await fetch("./song.ttml");
  const song = await parseLyrics(await response.text(), "ttml");
  view.lyrics = song.lyrics;
  view.songwriters = song.songwriters;
</script>
```

Assign an array directly to use your own parser. Each line has `text`, an integer
`startMs`, and optional `endMs` and `syllables`. Each syllable has a UTF-8 byte index
`byteStart` in the line and an `offsetMs` from its cue start. Simultaneous lines
form one cue and share any explicit end. A cue with only blank text clears the
highlight. Assign `[]` to clear the song or `null` to make the view idle. Replace
the array or theme object when changing it.

For untimed lyrics, pass an array of `{ text }` lines. The scroll layout shows
them in order, and the stage layout stays transparent. Set `songwriters` to a
string to supply credits from your own parser.

Set `source` to a selector or an audio or video element. Selectors resolve in the
element's DOM root when it connects or the property is assigned. Read the resolved
element through `mediaElement`. To use your own clock, leave `source` unset and
assign `currentTime` in seconds and `playing` in your playback loop. Each time
assignment is sampled as supplied. The `source`, `layout`, `current-time`, and
`playing` attributes set their corresponding properties. A bound media element
supplies both clock values.

Use `layout="stage"` for an overlay. Set the video's wrapper to `position: relative`
and the lyrics element to `position: absolute; inset: 0`. Stage shows the active
cue on a transparent overlay. A cue ends at the next cue or its explicit `endMs`,
whichever comes first. A final stage cue without an explicit end clears two seconds
after its last lyric timestamp. In the default `scroll` layout, visible cues follow
the clock with the theme's scroll motion.

- `theme` takes a partial [theme](#theme) object. Set it to `null` to clear the
  JavaScript overrides. Pass extra font files as `Uint8Array` values in `fonts`.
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

Rust callers can use `Timeline::parse_with_format` with `LyricFormat` to import
text, or `Timeline::from_lyrics` for structured input. Use
`Renderer::new_with_layout` for stage rendering.

### DOM backend preview

After building the web bundle, serve the repository root and open
[`web/demo.html`](web/demo.html) to play the syllable-timed sample or click a
lyric to seek. Use **Upload lyrics** to open an LRC, TTML, SRT, or QRC file and
**Upload song** to sync the lyrics to a local audio file. Both files stay in the
browser.

Set `backend="dom"` or `view.backend = "dom"` to render browser text. The default
backend is `canvas`. Both backends accept the same lyrics, clocks, layouts, events,
and renderer geometry API. The DOM view measures its own line wraps and mounts
only cues near the viewport. It jumps to seek destinations and uses the same
Rust scroll spring and lyric timing as canvas and CLI exports. During timed
scrolling, nearby cues scale to 97% around the full-size active cue. Reduced
motion makes cue changes immediate, steps through untimed lines when passive
scrolling is enabled, and disables syllable lift.
Held-word glow applies to whole text runs. Distance-based scroll duration uses
the distance to the target cue.

The DOM backend supports CSS and browser fonts, including supplied font files
and the bundled Inter font. In addition to the [CSS theme](#css-theme), it exposes
`--arpeggio-font-family`, `--arpeggio-font-size`, `--arpeggio-font-weight`,
`--arpeggio-line-spacing`, `--arpeggio-cue-gap`, and
`--arpeggio-highlight-color`. Timed syllables use the highlight color as their
ink and `--arpeggio-sweep-feather` as the soft edge width, which defaults to
`0.5em`. The shadow parts are `viewport`, `track`, `cue`, `active-cue`,
`line`, and `syllable`.

```css
arpeggio-lyrics[backend="dom"] {
  --arpeggio-font-family: Georgia, serif;
  --arpeggio-line-spacing: 1.35;
  --arpeggio-cue-gap: 0.4em;
  --arpeggio-highlight-color: gold;
}
```

For custom web views, initialize WASM and construct
`new PlaybackTimeline(lyricsJson, layout, themeJson, songwriters)`.
`timelineJson()` returns the normalized cues, including their complete Unicode
text runs and timing. `stateAt(timeMs)` returns the active cue index, scroll
position, next update time, current cue index, and highlight, lift, and glow
progress for each active run in line order. The active and current cue indices
use `-1` for no cue. The active index can identify the optional credits cue.
The next update is `Infinity` when the view can stay still indefinitely.
Call `free()` when you replace the timeline.

### DOM comparison benchmark

From the repository root, build the current web assets and run
`node scripts/benchmark-dom.mjs --harness ../lyrics-benchmark/bench` with the
built original benchmark harness available. The runner uses its pinned
Chromium and shared 48- and 384-line fixtures. It serves the canvas baseline at
`34746f38240a` and the opt-in DOM backend over loopback HTTP. The implementation
started from `07658d9038ff`. Six rotated trials per backend, fixture, and DPR
write raw measurements to `target/dom-benchmark.json`. Add `--check` for browser
assertions and screenshots at rest, during a cue transition, and at 135% zoom.

### CSS theme

Set custom properties on the component or an ancestor. The view updates while
playback is paused. The color properties accept CSS colors, including named
colors and alpha, and require browser support for CSS relative colors.

```css
arpeggio-lyrics {
  --arpeggio-active-color: white;
  --arpeggio-inactive-color: rgb(255 255 255 / 0.25);
  --arpeggio-background: #191b2b;
  --arpeggio-target-scroll-pos-ratio: 0.37;
  --arpeggio-line-scroll-duration: calc(150ms + 0.1s);
}

.light arpeggio-lyrics {
  --arpeggio-active-color: #171717;
  --arpeggio-inactive-color: #71717a;
  --arpeggio-background: #fafafa;
}
```

`--arpeggio-target-scroll-pos-ratio` sets `focus_position`. It ranges from 0 at
the top to 1 at the bottom and defaults to 0.4. `--arpeggio-line-scroll-duration`
sets the scroll duration. It accepts a non-negative CSS time in `ms` or `s`
and defaults to 520ms. Use `0ms` for instant scrolling. For a duration that
varies per line, use `calc(520ms + 30ms * distance)`. Arpeggio substitutes each
line's absolute cue distance from the target line for `distance` before the
browser evaluates the calculation. `scroll_duration_ms` in `view.theme`
overrides the CSS duration, including a distance formula. In JSON, use
`scroll_duration_per_line_ms` to add a fixed amount per cue of distance.
The duration and background apply to the scroll layout. Use ordinary CSS on
`arpeggio-lyrics` for sizing and borders.

For each setting, the order of precedence is `view.theme`, valid CSS, then the
built-in preset.

#### Optional renderer settings

| CSS property | JSON field | Effect |
| --- | --- | --- |
| `--arpeggio-disable-richsync` | `disable_richsync` | Set `true` to highlight whole lines in syllable-timed lyrics. |
| `--arpeggio-hide-credits` | `hide_credits` | Set `false` to show supplied songwriter credits at the end of the scroll view. Set `true` to hide them. |
| `--arpeggio-long-word-threshold` | `long_word_threshold_ms` | Add a glow to words held for at least this many milliseconds. |
| `--arpeggio-long-word-wrap-threshold` | `long_word_wrap_threshold` | Sweep the glow through individual letters of held words longer than this many characters. Shorter held spans glow as a unit. Uses a 1500ms held-word threshold if none is supplied. |
| `--arpeggio-line-synced-animation-delay` | `line_synced_animation_delay_ms` | Fade in the line highlight over this many milliseconds. Set `0` for an instant highlight. |
| `--arpeggio-swipe-lead-ratio` | `swipe_lead_ratio` | Start the swipe this fraction of the word duration before its timestamp, bounded by the line start. |
| `--arpeggio-swipe-duration-ratio` | `swipe_duration_ratio` | Run the swipe for this multiple of the timed span. Above `1` it can continue into the next word in the line. |
| `--arpeggio-lyric-ending-threshold-s` | `lyric_ending_threshold_s` | Start scrolling toward the next cue this many seconds before the current lyric ends. The highlight follows the original timestamps. |
| `--arpeggio-early-scroll-consider-s` | `early_scroll_consider_s` | On a scroll trigger, group cues this many seconds ahead. Grouped cues skip their own scroll and any new trigger can interrupt the current glide. |
| `--arpeggio-passive-scroll-enabled` | `passive_scroll_enabled` | Set `true` to drift through untimed lyrics in the scroll view. Set `false` to hold them still. |
| `--arpeggio-passive-scroll-seconds-per-line` | `passive_scroll_seconds_per_line` | Time to drift from one untimed line to the next. Setting it enables drifting unless explicitly disabled. The interval defaults to 3.5 seconds when enabled. |

The optional controls preserve the original preset when omitted. CSS booleans
use `true` or `false`. The thresholds, animation delay and ratios take unitless
numbers in the units given above.

## Theme

Pass a JSON file with `--theme theme.json`. Omitted fields use the built-in
preset, shown below. Use `#RRGGBB` or `#RRGGBBAA` for theme colors. For MP4 export,
use an opaque background. Text size is in pixels at 1080p, line spacing is a
multiplier, and focus position is a fraction of the viewport height. A zero
scroll duration switches between cues instantly. Enhanced LRC syllables and
single-word lines in regular LRC rise from their start time over their inferred
duration or `syllable_lift_duration_ms`, whichever is longer. They hold their
position while the cue remains active and settle during the scroll transition.
The lift is measured in pixels at the default text size of 72 at 1080p and
scales with the actual text size. The easing is `ease_out`, `ease_in_out`, or `linear`. Set
`syllable_lift_px` to zero to disable the lift. The web component also disables
the lift when the browser requests reduced motion.

A cue change ripples down the scroll view. The outgoing line leads, and each line
further along trails it by `scroll_stagger_ms`, up to eight lines. Set it to zero
to move every line together. As a cue comes into focus it grows to full size,
rises by `active_line_lift_px` (measured like the syllable lift), and brightens.
The outgoing cue shrinks, settles and dims back to the inactive color over the
same ease-out transition. `distance_fade` dims lines with their distance from
the focus line, from `0` for no fade to `1` for lines that fade out. The web
component turns off the stagger and both lifts when the browser requests
reduced motion.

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
  "scroll_duration_ms": 520,
  "scroll_stagger_ms": 36,
  "active_line_lift_px": 5,
  "distance_fade": 0.5,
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
