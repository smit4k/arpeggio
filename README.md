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

## Theme

Pass a JSON file with `--theme theme.json`. Omitted fields use the built-in
preset, shown below. Text size is in pixels at 1080p, line spacing is a
multiplier, and focus position is a fraction of the viewport height. A zero
scroll duration switches between cues instantly.

```json
{
  "font": "Inter Variable",
  "text_size": 72,
  "line_spacing": 1.28,
  "active_color": "#f7f0e0",
  "inactive_color": "#76716a",
  "background": "#191815",
  "focus_position": 0.4,
  "scroll_duration_ms": 250
}
```

Inter Variable is bundled. Use `--font path/to/font.ttf` to add a font and
set the theme's `font` to its family name. Supply fallback font files with
additional `--font` flags when lyrics need glyphs outside the bundled font.

The Rust library accepts a parsed timeline, viewport, theme, and optional
font bytes. `Renderer::frame_at` returns a borrowed RGBA frame at a given
playback time.
