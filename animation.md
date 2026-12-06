# Syllable lift

The Rust renderer owns the syllable lift so the web canvas and MP4 export use the same motion.

- For Enhanced LRC, start the rise at each timed span. In regular LRC, treat a single-word line as one span starting at the line timestamp. Use the next inline timestamp or the cue end to infer the span duration, with a 1,000 ms minimum. Ease out to 5% of the font size by default and hold the position while the cue is active. As the cue scrolls away, ease back to the baseline.
- Sweep the highlight through each timed span in reading order. Use the span's inferred duration, or 330 ms when no end is available. Cap line-only single-word sweeps with no explicit end at 330 ms so a pause before the next cue does not stretch the sweep. The highlight also runs with the lift turned off.
- Shape and wrap the full line first, then offset the syllable’s shaped glyph clusters when drawing. Keep line breaks, baseline spacing, and neighboring glyph positions stable.
- Expose lift distance, duration, and easing through the shared theme API and JSON. A zero lift disables the effect. Apply that setting when the browser requests reduced motion.
- Calculate the lift from the requested playback timestamp so pause, seek, and export agree. Have the web binding request frames while a lift or scroll is active, then wake at the next cue or syllable.

Use `fixtures/chorus-syllables.lrc` to check the rise, hold, and return. Verify that seeking to the same timestamp reproduces the same frame and that zero lift preserves the existing rendering.
