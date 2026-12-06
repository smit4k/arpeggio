use std::{collections::BTreeMap, time::Duration};

/// One event. All lyrics in the event become active together. Empty events clear the highlight.
#[derive(Debug, PartialEq, Eq)]
pub struct Cue {
    /// Offset-adjusted milliseconds from the start of playback. May be negative.
    pub time_ms: i64,
    pub lines: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// One-based source line number.
    pub line: usize,
    pub message: &'static str,
}

#[derive(Debug, Default)]
pub struct Timeline {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub offset_ms: i32,
    pub diagnostics: Vec<Diagnostic>,
    cues: Vec<Cue>,
}

impl Timeline {
    /// Parses a UTF-8 LRC file and keeps usable cues even when other tags are malformed.
    pub fn parse(source: &str) -> Self {
        let mut timeline = Self::default();
        let mut cues = BTreeMap::<_, Vec<_>>::new();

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
            if times.is_empty() {
                if text == raw.trim() {
                    warn("expected a time tag");
                }
                continue;
            }
            times.sort_unstable();
            times.dedup();
            for time in times {
                let lines = cues.entry(time).or_default();
                if !text.is_empty() {
                    lines.push(text.to_owned());
                }
            }
        }

        timeline.cues = cues
            .into_iter()
            .map(|(time, lines)| Cue {
                time_ms: time - i64::from(timeline.offset_ms),
                lines,
            })
            .collect();
        timeline
    }

    pub fn cues(&self) -> &[Cue] {
        &self.cues
    }

    /// The standalone video's length, including two seconds after the last cue.
    pub fn silent_duration(&self) -> Option<Duration> {
        let end_ms = (self.cues.last()?.time_ms + 2_000).max(0) as u64;
        Some(Duration::from_millis(end_ms))
    }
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
}
