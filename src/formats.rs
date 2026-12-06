mod qrc;
mod srt;
mod ttml;

use std::{fmt, str::FromStr};

use thiserror::Error;

use crate::{Diagnostic, Lyric, LyricError, Syllable, Timeline, lrc::MAX_EXACT_MS};

/// The format of a UTF-8 lyric source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricFormat {
    Lrc,
    Ttml,
    Srt,
    Qrc,
}

impl fmt::Display for LyricFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Lrc => "LRC",
            Self::Ttml => "TTML",
            Self::Srt => "SRT",
            Self::Qrc => "QRC",
        })
    }
}

impl FromStr for LyricFormat {
    type Err = ParseLyricsError;

    fn from_str(format: &str) -> Result<Self, Self::Err> {
        match format.to_ascii_lowercase().as_str() {
            "lrc" => Ok(Self::Lrc),
            "ttml" => Ok(Self::Ttml),
            "srt" => Ok(Self::Srt),
            "qrc" => Ok(Self::Qrc),
            _ => Err(ParseLyricsError::UnknownFormat(format.to_owned())),
        }
    }
}

#[derive(Debug, Error)]
pub enum ParseLyricsError {
    #[error("unknown lyric format {0:?}; expected lrc, ttml, srt, or qrc")]
    UnknownFormat(String),
    #[error("{format}: {message}")]
    Document {
        format: LyricFormat,
        message: String,
    },
    #[error("{format} has no usable lyrics{detail}")]
    NoLyrics { format: LyricFormat, detail: String },
    #[error("{format}: {source}")]
    Timeline {
        format: LyricFormat,
        #[source]
        source: LyricError,
    },
}

impl Timeline {
    /// Parses UTF-8 lyrics in the selected format.
    ///
    /// Imported cues retain recoverable warnings as source diagnostics. LRC
    /// uses the same parsing and plain-text fallback as [Self::parse].
    pub fn parse_with_format(source: &str, format: LyricFormat) -> Result<Self, ParseLyricsError> {
        let source = source.trim_start_matches('\u{feff}');
        let lyrics = match format {
            LyricFormat::Lrc => return Ok(Self::parse(source)),
            LyricFormat::Ttml => ttml::parse(source)?,
            LyricFormat::Srt => srt::parse(source),
            LyricFormat::Qrc => qrc::parse(source)?,
        };
        lyrics.finish(format)
    }
}

#[derive(Default)]
struct Import {
    lyrics: Vec<(usize, Lyric)>,
    diagnostics: Vec<Diagnostic>,
    title: Option<String>,
    artist: Option<String>,
    offset_ms: i32,
}

impl Import {
    fn warn(&mut self, line: usize, message: &'static str) {
        self.diagnostics.push(Diagnostic { line, message });
    }

    fn add(
        &mut self,
        line: usize,
        text: String,
        start_ms: i64,
        end_ms: Option<i64>,
        syllables: Vec<Syllable>,
    ) {
        if !text.trim().is_empty() {
            self.lyrics.push((
                line,
                Lyric {
                    text,
                    start_ms,
                    end_ms,
                    syllables,
                },
            ));
        }
    }

    fn finish(mut self, format: LyricFormat) -> Result<Timeline, ParseLyricsError> {
        if self.lyrics.is_empty() {
            let detail = self
                .diagnostics
                .first()
                .map_or_else(String::new, |warning| {
                    format!(" (line {}: {})", warning.line, warning.message)
                });
            return Err(ParseLyricsError::NoLyrics { format, detail });
        }

        self.lyrics.sort_by_key(|(_, lyric)| lyric.start_ms);
        let mut groups = self
            .lyrics
            .chunk_by_mut(|left, right| left.1.start_ms == right.1.start_ms)
            .peekable();
        while let Some(group) = groups.next() {
            let next = groups.peek().map(|group| group[0].1.start_ms);
            let Some(end) = group.iter().filter_map(|(_, lyric)| lyric.end_ms).min() else {
                continue;
            };
            let end = next.map_or(end, |next| next.min(end));
            let mut warned = None;
            for (line, lyric) in group {
                if lyric.end_ms.is_some_and(|old| old > end) && warned != Some(*line) {
                    self.diagnostics.push(Diagnostic {
                        line: *line,
                        message: "overlap shortened cue",
                    });
                    warned = Some(*line);
                }
                lyric.end_ms = Some(end);
            }
        }

        self.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
        let mut timeline =
            Timeline::from_lyrics(self.lyrics.into_iter().map(|(_, lyric)| lyric).collect())
                .map_err(|source| ParseLyricsError::Timeline { format, source })?;
        timeline.diagnostics = self.diagnostics;
        timeline.title = self.title;
        timeline.artist = self.artist;
        timeline.offset_ms = self.offset_ms;
        Ok(timeline)
    }
}

fn xml(source: &str, format: LyricFormat) -> Result<roxmltree::Document<'_>, ParseLyricsError> {
    roxmltree::Document::parse(source).map_err(|error| ParseLyricsError::Document {
        format,
        message: error.to_string(),
    })
}

fn unsigned(value: &str) -> Option<i64> {
    if value.is_empty() || !value.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok().filter(|&n| n <= MAX_EXACT_MS)
}

fn normalize_lines(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}
