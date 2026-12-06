use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub(crate) const LYRIC_TAIL_MS: i64 = 2_000;
pub(crate) const MAX_EXACT_MS: i64 = (1 << 53) - 1;

/// One event. All its lines come into focus together. Empty events clear the highlight.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Cue {
    /// Offset-adjusted milliseconds from the start of playback, or the ordinal for untimed lyrics.
    pub time_ms: i64,
    pub lines: Vec<String>,
}

/// The start of a timed span in a lyric line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Syllable {
    /// UTF-8 byte index in the line after removing the tags.
    pub byte_start: usize,
    /// Milliseconds since the line's cue.
    pub offset_ms: i64,
}

/// One structured lyric line. Lines with the same start form one cue.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Lyric {
    pub text: String,
    pub start_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syllables: Vec<Syllable>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LyricError {
    #[error("invalid start or end time for lyric at {0} ms")]
    Time(i64),
    #[error("invalid syllable timing or UTF-8 boundary for lyric at {0} ms")]
    Syllable(i64),
    #[error("conflicting end times for lyrics at {0} ms")]
    ConflictingEnds(i64),
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// One-based source line number.
    pub line: usize,
    pub message: &'static str,
}

#[derive(Debug, Default)]
pub struct Timeline {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub songwriters: Option<String>,
    pub offset_ms: i32,
    pub diagnostics: Vec<Diagnostic>,
    cues: Vec<Cue>,
    syllables: BTreeMap<(usize, usize), Vec<Syllable>>,
    ends: BTreeMap<usize, i64>,
    unsynced: bool,
}

impl Timeline {
    /// Builds an ordered view of lyrics without playback timestamps.
    pub fn from_unsynced(lines: Vec<String>) -> Self {
        Self {
            unsynced: true,
            cues: lines
                .into_iter()
                .filter(|line| !line.trim().is_empty())
                .enumerate()
                .map(|(index, line)| Cue {
                    time_ms: index as i64,
                    lines: vec![line],
                })
                .collect(),
            ..Self::default()
        }
    }

    pub fn is_unsynced(&self) -> bool {
        self.unsynced
    }

    /// Builds a timeline from parser-independent lines. Blank groups mark instrumental breaks.
    pub fn from_lyrics(mut lyrics: Vec<Lyric>) -> Result<Self, LyricError> {
        lyrics.sort_by_key(|lyric| lyric.start_ms);
        let mut timeline = Self::default();
        for Lyric {
            text,
            start_ms,
            end_ms,
            syllables,
        } in lyrics
        {
            if !(-MAX_EXACT_MS..=MAX_EXACT_MS).contains(&start_ms)
                || end_ms.is_some_and(|end| end <= start_ms || end > MAX_EXACT_MS)
            {
                return Err(LyricError::Time(start_ms));
            }
            if syllables.iter().any(|span| {
                !text.is_char_boundary(span.byte_start)
                    || !(0..=MAX_EXACT_MS).contains(&span.offset_ms)
                    || start_ms + span.offset_ms > MAX_EXACT_MS
            }) || syllables.windows(2).any(|pair| {
                pair[0].byte_start > pair[1].byte_start || pair[0].offset_ms > pair[1].offset_ms
            }) {
                return Err(LyricError::Syllable(start_ms));
            }
            if timeline
                .cues
                .last()
                .is_none_or(|cue| cue.time_ms != start_ms)
            {
                timeline.cues.push(Cue {
                    time_ms: start_ms,
                    lines: Vec::new(),
                });
            }
            let index = timeline.cues.len() - 1;
            if let Some(end) = end_ms
                && timeline
                    .ends
                    .insert(index, end)
                    .is_some_and(|previous| previous != end)
            {
                return Err(LyricError::ConflictingEnds(start_ms));
            }
            if !text.trim().is_empty() {
                let lines = &mut timeline.cues[index].lines;
                if !syllables.is_empty() {
                    timeline.syllables.insert((index, lines.len()), syllables);
                }
                lines.push(text);
            }
        }
        Ok(timeline)
    }

    /// Parses a UTF-8 LRC file and keeps usable cues even when other tags are malformed.
    pub fn parse(source: &str) -> Self {
        let mut timeline = Self::default();
        let mut cues = BTreeMap::<_, Vec<_>>::new();
        let mut untimed = Vec::new();

        for (index, raw) in source.trim_start_matches('\u{feff}').lines().enumerate() {
            let mut text = raw.trim();
            if text.is_empty() {
                continue;
            }

            let mut times = Vec::new();
            let mut warn = |message| {
                timeline.diagnostics.push(Diagnostic {
                    line: index + 1,
                    message,
                });
            };
            if let Some((key, value)) = text
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|tag| tag.split_once(':'))
                .filter(|(key, _)| {
                    !key.is_empty() && key.bytes().all(|c| c.is_ascii_alphabetic() || c == b'#')
                })
            {
                match key.to_ascii_lowercase().as_str() {
                    "ti" => timeline.title = Some(value.trim().to_owned()),
                    "ar" => timeline.artist = Some(value.trim().to_owned()),
                    "au" => timeline.songwriters = Some(value.trim().to_owned()),
                    "offset" => match value.trim().parse() {
                        Ok(offset) => timeline.offset_ms = offset,
                        Err(_) => warn("invalid offset"),
                    },
                    _ => {}
                }
                continue;
            }

            while let Some(rest) = text.strip_prefix('[') {
                // Bracketed words after time tags are part of the lyric.
                if !times.is_empty() && !rest.starts_with(|c: char| c.is_ascii_digit()) {
                    break;
                }
                let Some((tag, suffix)) = rest.split_once(']') else {
                    warn("unclosed time tag");
                    text = "";
                    break;
                };
                match parse_time(tag) {
                    Some(time) => times.push(time),
                    None => warn("invalid time tag"),
                }
                text = suffix.trim_start();
            }
            let Some(&start) = times.first() else {
                if text == raw.trim() {
                    warn("expected a time tag");
                    if !text.starts_with('[') {
                        untimed.push(text.to_owned());
                    }
                }
                continue;
            };
            let (lyric, syllables) = parse_lyric(text, start, warn);
            times.sort_unstable();
            times.dedup();
            for time in times {
                let lines = cues.entry(time).or_default();
                if !lyric.trim().is_empty() {
                    lines.push((lyric.clone(), syllables.clone()));
                }
            }
        }

        if cues.is_empty() && !untimed.is_empty() && timeline.diagnostics.len() == untimed.len() {
            timeline.diagnostics.clear();
            let untimed = Self::from_unsynced(untimed);
            timeline.unsynced = true;
            timeline.cues = untimed.cues;
        }
        for (cue_index, (time, lines)) in cues.into_iter().enumerate() {
            let lines = lines
                .into_iter()
                .enumerate()
                .map(|(line_index, (text, syllables))| {
                    if !syllables.is_empty() {
                        timeline
                            .syllables
                            .insert((cue_index, line_index), syllables);
                    }
                    text
                })
                .collect();
            timeline.cues.push(Cue {
                time_ms: time - i64::from(timeline.offset_ms),
                lines,
            });
        }
        timeline
    }

    pub fn cues(&self) -> &[Cue] {
        &self.cues
    }

    /// Returns an explicitly supplied cue end, if any.
    pub fn end_ms(&self, cue: usize) -> Option<i64> {
        self.ends.get(&cue).copied()
    }

    pub(crate) fn last_lyric_timestamp(&self, cue: usize) -> i64 {
        let start = self.cues[cue].time_ms;
        self.syllables
            .range((cue, 0)..=(cue, usize::MAX))
            .filter_map(|(_, spans)| spans.last().map(|span| start + span.offset_ms))
            .fold(start, i64::max)
    }

    pub fn credits_time_ms(&self) -> i64 {
        self.cues.len().checked_sub(1).map_or(0, |last| {
            if self.unsynced {
                return self.cues.len() as i64;
            }
            self.end_ms(last)
                .unwrap_or_else(|| self.last_lyric_timestamp(last) + LYRIC_TAIL_MS)
        })
    }

    pub(crate) fn credits_label(&self) -> Option<String> {
        self.songwriters
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| format!("Written by {name}"))
    }

    /// Returns the inline timings for one line in a cue, if supplied.
    pub fn syllables(&self, cue_index: usize, line_index: usize) -> &[Syllable] {
        self.syllables
            .get(&(cue_index, line_index))
            .map_or(&[], Vec::as_slice)
    }

    /// The standalone video's length. Without an explicit end, add two seconds after the last timestamp.
    pub fn silent_duration(&self) -> Option<Duration> {
        if self.unsynced {
            return None;
        }
        let last = self.cues.len().checked_sub(1)?;
        if let Some(end) = self.end_ms(last) {
            return Some(Duration::from_millis(end.max(0) as u64));
        }
        let last_cue = self.cues[last].time_ms;
        let last_time = self
            .syllables
            .iter()
            .filter_map(|(&(cue, _), spans)| {
                spans
                    .last()
                    .map(|span| self.cues[cue].time_ms + span.offset_ms)
                    .filter(|&time| self.end_ms(cue).is_none_or(|end| time < end))
            })
            .fold(last_cue, i64::max);
        let end_ms = (last_time + LYRIC_TAIL_MS).max(0) as u64;
        Some(Duration::from_millis(end_ms))
    }
}

fn parse_lyric(
    mut source: &str,
    start: i64,
    mut warn: impl FnMut(&'static str),
) -> (String, Vec<Syllable>) {
    let mut text = String::with_capacity(source.len());
    let mut spans = Vec::new();
    let mut previous = start;
    while let Some((prefix, rest)) = source.split_once('<') {
        text.push_str(prefix);
        let end = rest.find(['<', '>']).unwrap_or(rest.len());
        let tag = &rest[..end];
        let timed = tag.split_once(':').is_some_and(|(minutes, _)| {
            !minutes.is_empty() && minutes.bytes().all(|byte| byte.is_ascii_digit())
        });
        if timed && rest.as_bytes().get(end) == Some(&b'>') {
            match parse_time(tag) {
                Some(time) if time >= previous => {
                    spans.push(Syllable {
                        byte_start: text.len(),
                        offset_ms: time - start,
                    });
                    previous = time;
                }
                _ => warn("invalid or out-of-order syllable time tag"),
            }
            source = &rest[end + 1..];
        } else {
            if timed {
                warn("unclosed syllable time tag");
            }
            text.push('<');
            source = rest;
        }
    }
    text.push_str(source);
    (text, spans)
}

fn parse_time(tag: &str) -> Option<i64> {
    fn decimal(part: &str) -> Option<u32> {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    }

    let (minutes, clock) = tag.split_once(':')?;
    let (seconds, millis) = match clock.split_once('.') {
        Some((seconds, fraction)) if (1..=3).contains(&fraction.len()) => (
            seconds,
            decimal(fraction)? * 10_u32.pow(3 - fraction.len() as u32),
        ),
        Some(_) => return None,
        None => (clock, 0),
    };
    let seconds = decimal(seconds)?;
    if seconds >= 60 {
        return None;
    }
    Some(i64::from(decimal(minutes)?) * 60_000 + i64::from(seconds * 1_000 + millis))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_lyrics_keep_line_order_and_songwriter_metadata() {
        let timeline = Timeline::parse("[au:Writer Name]\nFirst line\n\nSecond line\n");
        assert!(timeline.is_unsynced());
        assert_eq!(timeline.songwriters.as_deref(), Some("Writer Name"));
        assert!(timeline.diagnostics.is_empty());
        assert_eq!(timeline.cues()[0].lines, ["First line"]);
        assert_eq!(timeline.cues()[1].lines, ["Second line"]);
        assert_eq!(timeline.silent_duration(), None);
        assert!(!Timeline::parse("[00:72]Invalid").is_unsynced());
    }

    #[test]
    fn structured_lyrics_sort_groups_and_preserve_preroll_breaks_and_spans() {
        let span = Syllable {
            byte_start: 2,
            offset_ms: 20,
        };
        let mut lead = lyric("Écho", -50, Some(250));
        lead.syllables.push(span);
        let timeline = Timeline::from_lyrics(vec![
            lyric("", 400, None),
            lead,
            lyric("Harmony", -50, None),
        ])
        .unwrap();
        assert_eq!(
            timeline.cues(),
            &[
                Cue {
                    time_ms: -50,
                    lines: vec!["Écho".into(), "Harmony".into()]
                },
                Cue {
                    time_ms: 400,
                    lines: vec![]
                },
            ]
        );
        assert_eq!(timeline.end_ms(0), Some(250));
        assert_eq!(timeline.syllables(0, 0), &[span]);
    }

    #[test]
    fn structured_lyrics_reject_invalid_boundaries_and_times() {
        let mut line = lyric("Écho", 0, None);
        line.syllables.push(Syllable {
            byte_start: 1,
            offset_ms: 20,
        });
        assert_eq!(
            Timeline::from_lyrics(vec![line]).unwrap_err(),
            LyricError::Syllable(0)
        );
        assert_eq!(
            Timeline::from_lyrics(vec![lyric("late", 10, Some(10))]).unwrap_err(),
            LyricError::Time(10)
        );
        assert_eq!(
            Timeline::from_lyrics(vec![lyric("A", 0, Some(10)), lyric("B", 0, Some(20))])
                .unwrap_err(),
            LyricError::ConflictingEnds(0)
        );
    }

    fn lyric(text: &str, start_ms: i64, end_ms: Option<i64>) -> Lyric {
        Lyric {
            text: text.into(),
            start_ms,
            end_ms,
            syllables: vec![],
        }
    }

    #[test]
    fn groups_repeats_and_applies_offsets_without_merging_preroll() {
        let lrc = Timeline::parse(concat!(
            "\u{feff}[ti: Title]\r\n[ar: Artist]\n[offset:+200]\n",
            "[00:00.1][00:01.000][00:00.10]First\n",
            "[00:00.15][00:80.1]Second\n",
            "[00:01]Harmony\n[00:01]\n[00:02]\nplain text\n"
        ));
        assert_eq!(lrc.title.as_deref(), Some("Title"));
        assert_eq!(lrc.artist.as_deref(), Some("Artist"));
        assert_eq!(
            lrc.cues
                .iter()
                .map(|cue| (cue.time_ms, cue.lines.len()))
                .collect::<Vec<_>>(),
            [(-100, 1), (-50, 1), (800, 2), (1800, 0)]
        );
        assert_eq!(lrc.cues[2].lines, ["First", "Harmony"]);
        assert_eq!(
            lrc.diagnostics
                .iter()
                .map(|warning| warning.line)
                .collect::<Vec<_>>(),
            [5, 9]
        );
        assert_eq!(lrc.silent_duration(), Some(Duration::from_millis(3800)));
    }

    #[test]
    fn silent_duration_ends_two_seconds_after_a_preroll_cue() {
        let lrc = Timeline::parse("[offset:2000]\n[00:01]Preroll");
        assert_eq!(lrc.silent_duration(), Some(Duration::from_secs(1)));
    }

    #[test]
    fn recovers_from_invalid_tags_and_keeps_bracketed_lyrics() {
        let lrc = Timeline::parse("[offset:-250]\n[offset:oops]\n[bad][1:02.3] [Chorus]\n[01:03");
        assert_eq!(lrc.cues[0].time_ms, 62_550);
        assert_eq!(lrc.cues[0].lines, ["[Chorus]"]);
        assert_eq!(lrc.diagnostics.len(), 3);
    }

    #[test]
    fn repeats_inline_timings_and_uses_the_last_timestamp_for_the_tail() {
        let lrc = Timeline::parse(
            "[offset:50]\n[00:01][00:03]<00:01>É<00:01.20>cho <00:61>here<00:01.10>!<00:02.75>",
        );
        assert_eq!(lrc.cues[0].lines, ["Écho here!"]);
        assert_eq!(lrc.cues[1].time_ms, 2950);
        assert_eq!(
            lrc.syllables(1, 0),
            [
                Syllable {
                    byte_start: 0,
                    offset_ms: 0
                },
                Syllable {
                    byte_start: 2,
                    offset_ms: 200
                },
                Syllable {
                    byte_start: 11,
                    offset_ms: 1750
                },
            ]
        );
        assert_eq!(lrc.diagnostics.len(), 2);
        assert_eq!(lrc.silent_duration(), Some(Duration::from_millis(6700)));
    }
}
