use std::ops::Range;

use crate::{Cue, Layout, Theme, Timeline, lrc::LYRIC_TAIL_MS};

pub(crate) const INACTIVE_SCALE: f32 = 0.97;
/// Lines further than this from the line leading a scroll share its longest delay.
pub(crate) const STAGGER_LINES: f64 = 8.0;
/// Lines start fading one line from the focus and reach full fade this many lines further.
const FADE_LINES: f32 = 4.0;

#[derive(Default)]
pub(crate) struct Spring {
    start: f64,
    pub target: f64,
    duration_ms: f64,
    start_ms: f64,
    velocity: f64,
}

impl Spring {
    pub fn new(
        start_ms: f64,
        duration_ms: f64,
        target: f64,
        (start, velocity): (f64, f64),
    ) -> Self {
        Self {
            start,
            target,
            duration_ms,
            start_ms,
            velocity,
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), expect(dead_code))]
    pub fn start_ms(&self) -> f64 {
        self.start_ms
    }

    /// The direction of travel, which decides which side of the focus trails the motion.
    #[cfg_attr(not(target_arch = "wasm32"), expect(dead_code))]
    pub fn direction(&self) -> f64 {
        (self.target - self.start).signum()
    }

    pub fn moving(&self, now: f64) -> bool {
        self.duration_ms > 0.0
            && now - self.start_ms < self.duration_ms
            && (self.start != self.target || self.velocity != 0.0)
    }

    pub fn sample(&self, now: f64) -> (f64, f64) {
        if !self.moving(now) {
            return (self.target, 0.0);
        }
        let t = ((now - self.start_ms) / self.duration_ms).max(0.0);
        // The spring overshoots by less than half a percent from rest. Taper the tail to settle on time.
        let delta = self.start - self.target;
        let damping = 7.0;
        let frequency = 4.0;
        let (sin, cos) = (frequency * t).sin_cos();
        let slope = (self.velocity * self.duration_ms + damping * delta) / frequency;
        let offset = delta * cos + slope * sin;
        let velocity = frequency * (slope * cos - delta * sin) - damping * offset;
        let decay = (-damping * t).exp();
        let tail = ((t - 0.75) * 4.0).max(0.0);
        let weight = 1.0 - tail * tail * (3.0 - 2.0 * tail);
        let weight_slope = -24.0 * tail * (1.0 - tail);
        (
            self.target + weight * decay * offset,
            decay * (weight * velocity + weight_slope * offset) / self.duration_ms,
        )
    }
}

pub(crate) fn motion_remaining(elapsed_ms: f64, duration_ms: f64) -> f32 {
    if duration_ms == 0.0 {
        return 0.0;
    }
    1.0 - crate::Easing::EaseInOut.sample((elapsed_ms / duration_ms).clamp(0.0, 1.0) as f32)
}

pub(crate) fn focus_duration(duration_ms: f64) -> f64 {
    duration_ms.min(420.0)
}

/// How far a cue has come into focus, from zero to one. Both directions ease out so the line
/// responds at once on a cue change and settles softly.
pub(crate) fn focus_progress(since_start_ms: f64, since_end_ms: f64, duration_ms: f64) -> f32 {
    if duration_ms == 0.0 {
        return f32::from(since_start_ms >= 0.0 && since_end_ms < 0.0);
    }
    let ease = |elapsed: f64| {
        crate::Easing::EaseOut.sample((elapsed / duration_ms).clamp(0.0, 1.0) as f32)
    };
    ease(since_start_ms) * (1.0 - ease(since_end_ms))
}

/// Delay before a line follows a scroll, from its distance in lines past the line at the lead
/// position, measured in the direction of travel.
pub(crate) fn stagger_delay(stagger_ms: f64, lines_behind: f64) -> f64 {
    stagger_ms * lines_behind.clamp(0.0, STAGGER_LINES)
}

/// Opacity of a line from its distance, in lines, to the focus position.
pub(crate) fn distance_opacity(fade: f32, lines: f32) -> f32 {
    let t = ((lines.abs() - 1.0) / FADE_LINES).clamp(0.0, 1.0);
    1.0 - fade * t * t * (3.0 - 2.0 * t)
}

pub(crate) struct Playback {
    pub cues: Vec<CueTiming>,
    pub credits: Option<usize>,
    pub passive_scroll_ms: Option<f64>,
    pub unsynced: bool,
}

pub(crate) struct CueTiming {
    pub time_ms: i64,
    pub end_ms: Option<i64>,
    pub active: bool,
    pub syllable_offsets: Vec<i64>,
    pub lines: Vec<Vec<Run>>,
}

#[derive(Default)]
pub(crate) struct Run {
    pub bytes: Range<usize>,
    pub offset_ms: i64,
    pub lift_ms: i64,
    pub highlight_ms: i64,
    pub lead_ms: i64,
    pub whole_span: bool,
    pub glow_ms: i64,
    pub letter_glow: bool,
}

impl Run {
    pub fn motion_window(&self, cue_start: i64, cue_end: Option<i64>) -> Option<(i64, i64)> {
        let start = cue_start + self.offset_ms.max(0);
        let highlight_start = start - self.lead_ms;
        let finish = start
            .saturating_add(self.lift_ms.max(self.glow_ms))
            .max(highlight_start.saturating_add(self.highlight_ms));
        (finish > highlight_start).then(|| {
            (
                highlight_start,
                cue_end.map_or(finish, |end| end.min(finish)),
            )
        })
    }
}

impl Playback {
    pub fn credits_cue(timeline: &Timeline, layout: Layout, theme: &Theme) -> Option<Cue> {
        (layout == Layout::Scroll && theme.hide_credits == Some(false))
            .then(|| timeline.credits_label())
            .flatten()
            .map(|label| Cue {
                time_ms: timeline.credits_time_ms(),
                lines: vec![label],
            })
    }

    pub fn new(timeline: &Timeline, layout: Layout, theme: &Theme, credits: Option<&Cue>) -> Self {
        let lyrics_count = timeline.cues().len();
        let unsynced = timeline.is_unsynced();
        let min_lift_ms = if theme.syllable_lift_px > 0.0 {
            i64::from(theme.syllable_lift_duration_ms)
        } else {
            0
        };
        let held_threshold = theme
            .long_word_threshold_ms
            .or(theme.long_word_wrap_threshold.map(|_| 1_500));
        let highlight_enabled = theme.highlight_colors_differ() || held_threshold.is_some();
        let mut cues = Vec::with_capacity(lyrics_count + usize::from(credits.is_some()));
        for (index, cue) in timeline.cues().iter().chain(credits).enumerate() {
            let explicit_end = timeline.end_ms(index);
            let lyric_end = explicit_end
                .into_iter()
                .chain(
                    timeline
                        .cues()
                        .get(index + 1)
                        .or(credits.filter(|_| index + 1 == lyrics_count))
                        .map(|next| next.time_ms),
                )
                .min();
            let end_ms = lyric_end.or_else(|| {
                (layout == Layout::Stage)
                    .then(|| timeline.last_lyric_timestamp(index) + LYRIC_TAIL_MS)
            });
            let mut syllable_offsets = Vec::new();
            let lines = cue
                .lines
                .iter()
                .enumerate()
                .map(|(line, text)| {
                    let timed = timeline.syllables(index, line);
                    let force_line = theme.disable_richsync && !timed.is_empty();
                    let spans = if force_line { &[] } else { timed };
                    syllable_offsets.extend(
                        spans
                            .iter()
                            .filter(|span| span.byte_start < text.len())
                            .map(|span| span.offset_ms),
                    );
                    let synced = !unsynced && index < lyrics_count;
                    // Only syllable timing drives a swipe or lift. A line-only cue lights up as a
                    // whole line rather than inventing timing inside it.
                    let animated = synced && !spans.is_empty();
                    let fade = (synced && spans.is_empty())
                        .then_some(theme.line_synced_animation_delay_ms)
                        .flatten();
                    (0..=spans.len())
                        .map(|next| {
                            let start = spans[..next].last();
                            let following = spans.get(next);
                            let bytes = start.map_or(0, |span| span.byte_start)
                                ..following.map_or(text.len(), |span| span.byte_start);
                            let offset_ms = start.map_or(i64::MIN, |span| span.offset_ms);
                            let mut run = Run {
                                bytes,
                                offset_ms,
                                ..Run::default()
                            };
                            let start_ms = cue.time_ms + offset_ms.max(0);
                            let visible = text[run.bytes.clone()].trim();
                            if (!animated && fade.is_none())
                                || visible.is_empty()
                                || end_ms.is_some_and(|end| start_ms >= end)
                            {
                                return run;
                            }
                            let span_ms = following
                                .map(|span| cue.time_ms + span.offset_ms)
                                .into_iter()
                                .chain(lyric_end)
                                .min()
                                .map(|end| end - start_ms);
                            if animated && min_lift_ms > 0 {
                                run.lift_ms = span_ms.unwrap_or(0).max(min_lift_ms);
                            }
                            if highlight_enabled {
                                let duration = span_ms.unwrap_or(330);
                                run.highlight_ms = if let Some(delay) = fade {
                                    i64::from(delay)
                                } else {
                                    run.lead_ms =
                                        ((duration as f64 * theme.swipe_lead_ratio).round() as i64)
                                            .min(offset_ms.max(0));
                                    if theme.swipe_duration_ratio == 1.0 {
                                        duration
                                    } else {
                                        (duration as f64 * theme.swipe_duration_ratio).round()
                                            as i64
                                    }
                                };
                            }
                            run.whole_span = fade.is_some();
                            run.glow_ms = span_ms
                                .filter(|&ms| {
                                    held_threshold
                                        .is_some_and(|threshold| ms >= i64::from(threshold))
                                })
                                .unwrap_or(0);
                            run.letter_glow = run.glow_ms > 0
                                && theme
                                    .long_word_wrap_threshold
                                    .is_some_and(|max| visible.chars().count() > max as usize);
                            run
                        })
                        .collect()
                })
                .collect();
            syllable_offsets.sort_unstable();
            syllable_offsets.dedup();
            syllable_offsets.retain(|offset| end_ms.is_none_or(|end| cue.time_ms + offset < end));
            cues.push(CueTiming {
                time_ms: cue.time_ms,
                end_ms,
                active: !cue.lines.is_empty(),
                syllable_offsets,
                lines,
            });
        }
        Self {
            cues,
            credits: credits.map(|_| lyrics_count),
            passive_scroll_ms: (layout == Layout::Scroll && unsynced)
                .then(|| theme.passive_scroll_ms())
                .flatten(),
            unsynced,
        }
    }

    pub fn current(&self, time_ms: f64) -> Option<usize> {
        self.cues
            .partition_point(|cue| cue.time_ms as f64 <= time_ms)
            .checked_sub(1)
    }

    pub fn active(&self, current: Option<usize>, time_ms: f64) -> Option<usize> {
        current.filter(|&index| !self.unsynced && self.cues[index].active_at(time_ms))
    }

    pub fn passive_position(&self, time_ms: f64) -> f64 {
        self.passive_scroll_ms.map_or(0.0, |ms| {
            (time_ms / ms).min(self.cues.len().saturating_sub(1) as f64)
        })
    }

    pub fn scroll_triggers(&self, theme: &Theme) -> Vec<(i64, usize)> {
        let lookahead = (theme.early_scroll_consider_s * 1_000.0).round() as i64;
        let handoff = (theme.lyric_ending_threshold_s * 1_000.0).round() as i64;
        let lyrics_count = self.credits.unwrap_or(self.cues.len());
        let mut triggers = Vec::with_capacity(self.cues.len());
        let mut index = 0;
        while let Some(cue) = self.cues.get(index) {
            let mut time_ms = cue.time_ms;
            if index > 0 && index < lyrics_count && handoff > 0 && self.cues[index - 1].active {
                let previous = &self.cues[index - 1];
                let end = previous.end_ms.unwrap_or(time_ms).min(time_ms);
                time_ms = end.saturating_sub(handoff).max(previous.time_ms);
            }
            let target = if lookahead > 0 && index < lyrics_count {
                self.cues[..lyrics_count]
                    .partition_point(|cue| cue.time_ms <= time_ms.saturating_add(lookahead))
                    .saturating_sub(1)
                    .max(index)
            } else {
                index
            };
            triggers.push((time_ms, target));
            index = target + 1;
        }
        triggers
    }
}

impl CueTiming {
    pub fn active_at(&self, time_ms: f64) -> bool {
        self.active && self.end_ms.is_none_or(|end| time_ms < end as f64)
    }

    pub fn highlighted_through(&self, elapsed: f64) -> i64 {
        let next = self
            .syllable_offsets
            .partition_point(|&offset| offset as f64 <= elapsed);
        self.syllable_offsets[..next]
            .last()
            .copied()
            .unwrap_or(i64::MIN)
    }

    pub fn next_syllable(&self, elapsed: f64) -> Option<i64> {
        let next = self
            .syllable_offsets
            .partition_point(|&offset| offset as f64 <= elapsed);
        self.syllable_offsets
            .get(next)
            .map(|offset| self.time_ms + offset)
    }
}

pub(crate) fn progress(elapsed_ms: f64, offset_ms: i64, duration_ms: i64) -> f32 {
    ((elapsed_ms - offset_ms.max(0) as f64) / duration_ms as f64).clamp(0.0, 1.0) as f32
}

pub(crate) fn sweep_progress(elapsed: f64, offset_ms: i64, lead_ms: i64, duration_ms: i64) -> f32 {
    progress(elapsed + lead_ms as f64, offset_ms, duration_ms)
}

pub(crate) fn lift_progress(
    elapsed: f64,
    offset_ms: i64,
    duration_ms: i64,
    easing: crate::Easing,
) -> f32 {
    if duration_ms > 0 {
        easing.sample(progress(elapsed, offset_ms, duration_ms))
    } else {
        0.0
    }
}

pub(crate) fn glow_progress(elapsed: f64, offset_ms: i64, duration_ms: i64) -> f32 {
    if duration_ms > 0 && elapsed >= offset_ms.max(0) as f64 {
        1.0 - progress(elapsed, offset_ms, duration_ms)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retargeting_preserves_spring_position_and_velocity() {
        let spring = Spring::new(100.0, 250.0, 1.0, (0.0, 0.0));
        let sample = spring.sample(135.0);
        assert!(sample.0 > 0.0 && sample.0 < 1.0 && sample.1 > 0.0);
        let retargeted = Spring::new(135.0, 250.0, 2.0, sample);
        let at_handoff = retargeted.sample(135.0);
        assert!((at_handoff.0 - sample.0).abs() < 1e-12);
        assert!((at_handoff.1 - sample.1).abs() < 1e-12);
        assert_eq!(retargeted.sample(385.0), (2.0, 0.0));
        assert_eq!(
            Spring::new(135.0, 0.0, 2.0, sample).sample(135.0),
            (2.0, 0.0)
        );
    }

    #[test]
    fn absolute_time_replays_grouped_unicode_cues_and_stage_expiry() {
        let timeline = Timeline::parse(
            "[00:01]<00:01>שלום <00:01.40>你好\n[00:01]Translation\n[00:02]\n[00:03]Last line",
        );
        for layout in [Layout::Scroll, Layout::Stage] {
            let playback = Playback::new(&timeline, layout, &Theme::default(), None);
            let at = |time| playback.active(playback.current(time), time);
            let first = &playback.cues[0];
            assert_eq!(first.lines.len(), 2);
            let text = &timeline.cues()[0].lines[0];
            assert_eq!(&text[first.lines[0][1].bytes.clone()], "שלום ");
            assert_eq!(&text[first.lines[0][2].bytes.clone()], "你好");
            assert_eq!(at(999.999), None);
            assert_eq!(at(1_000.0), Some(0));
            assert_eq!(first.highlighted_through(399.99), 0);
            assert_eq!(first.highlighted_through(400.0), 400);
            assert_eq!(progress(200.0, 0, first.lines[0][1].highlight_ms), 0.5);
            assert_eq!(at(2_000.0), None);
            assert_eq!(at(3_000.0), Some(2));
            assert_eq!(at(4_999.999), Some(2));
            assert_eq!(at(5_000.0), (layout == Layout::Scroll).then_some(2));
            assert_eq!(at(1_000.0), Some(0));
        }
    }
}
