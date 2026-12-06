use std::{process::Command, time::Duration};

use arpeggio::{LyricFormat, ParseLyricsError, Syllable, Timeline};

#[test]
fn subrip_keeps_multiline_captions_and_warns_about_shortened_cues() {
    let source = include_str!("../fixtures/chorus.srt").replace('\n', "\r\n");
    let timeline =
        Timeline::parse_with_format(&format!("\u{feff}{source}"), LyricFormat::Srt).unwrap();
    assert_eq!(timeline.cues()[0].lines, ["Écho", "Second line", "Harmony"]);
    assert_eq!(timeline.cues()[1].lines, ["Hold"]);
    assert_eq!(timeline.cues()[2].lines, ["Last line"]);
    assert_eq!(timeline.end_ms(0), Some(220));
    assert_eq!(timeline.end_ms(1), Some(450));
    assert_eq!(timeline.silent_duration(), Some(Duration::from_millis(600)));
    let warnings: Vec<_> = timeline
        .diagnostics
        .iter()
        .map(|warning| (warning.line, warning.message))
        .collect();
    assert_eq!(
        warnings,
        [
            (7, "overlap shortened cue"),
            (11, "invalid SRT timing"),
            (15, "overlap shortened cue"),
        ]
    );
}

#[test]
fn standard_ttml_resolves_parents_and_splits_rows() {
    let timeline =
        Timeline::parse_with_format(include_str!("../fixtures/chorus.ttml"), LyricFormat::Ttml)
            .unwrap();
    assert_eq!(timeline.title.as_deref(), Some("After the Signal"));
    assert_eq!(timeline.cues()[0].time_ms, 1_750);
    assert_eq!(timeline.cues()[0].lines, ["Écho 世界", "Second line"]);
    assert_eq!(timeline.end_ms(0), Some(3_000));
    assert_eq!(timeline.syllables(0, 0), &[span(0, 0), span(6, 500)]);
    assert_eq!(timeline.cues()[1].time_ms, 3_250);
    assert_eq!(timeline.end_ms(1), Some(4_000));
    assert_eq!(timeline.diagnostics[0].line, 8);
}

#[test]
fn apple_ttml_uses_absolute_times_and_keeps_primary_lyrics() {
    let timeline = Timeline::parse_with_format(
        include_str!("../fixtures/chorus-apple.ttml"),
        LyricFormat::Ttml,
    )
    .unwrap();
    assert_eq!(timeline.cues()[0].time_ms, 1_000);
    assert_eq!(timeline.cues()[0].lines, ["Écho 世界"]);
    assert_eq!(timeline.end_ms(0), Some(2_000));
    assert_eq!(timeline.syllables(0, 0), &[span(0, 0), span(6, 500)]);
    assert!(timeline.diagnostics.is_empty());
}

#[test]
fn qrc_xml_preserves_literal_and_escaped_newlines_and_offsets() {
    let timeline =
        Timeline::parse_with_format(include_str!("../fixtures/chorus.qrc"), LyricFormat::Qrc)
            .unwrap();
    assert_eq!(timeline.title.as_deref(), Some("Signal & Noise"));
    assert_eq!(timeline.artist.as_deref(), Some("Demo"));
    assert_eq!(timeline.cues()[0].time_ms, 90);
    assert_eq!(timeline.cues()[0].lines, ["Écho 世界"]);
    assert_eq!(timeline.end_ms(0), Some(290));
    assert_eq!(timeline.syllables(0, 0), &[span(0, 0), span(6, 120)]);
    assert_eq!(timeline.cues()[1].time_ms, 390);
    assert_eq!(timeline.end_ms(1), None);
    assert_eq!(timeline.cues()[2].lines, ["\"Last\""]);
    assert_eq!(timeline.silent_duration(), Some(Duration::from_millis(730)));
    assert!(timeline.diagnostics.is_empty());
}

#[test]
fn plaintext_qrc_preserves_parentheses_and_recovers_bad_timing() {
    let source =
        "[100,400](Hey) (100,100)you(200,100)\r[bad,50]Skip\r[500,0]Always (700,100)here(600,100)";
    let timeline = Timeline::parse_with_format(source, LyricFormat::Qrc).unwrap();
    assert_eq!(timeline.cues()[0].lines, ["(Hey) you"]);
    assert_eq!(timeline.syllables(0, 0), &[span(0, 0), span(6, 100)]);
    assert_eq!(timeline.cues()[1].lines, ["Always here"]);
    assert!(timeline.syllables(1, 0).is_empty());
    assert_eq!(
        timeline.silent_duration(),
        Some(Duration::from_millis(2_500))
    );
    assert_eq!(
        timeline
            .diagnostics
            .iter()
            .map(|warning| warning.line)
            .collect::<Vec<_>>(),
        [2, 3]
    );
}

#[test]
fn rejects_unusable_formats_and_external_xml_entities() {
    assert!(matches!(
        Timeline::parse_with_format("00ff00ff", LyricFormat::Qrc),
        Err(ParseLyricsError::NoLyrics {
            format: LyricFormat::Qrc,
            ..
        })
    ));
    assert!(matches!(
        Timeline::parse_with_format("Not a caption", LyricFormat::Srt),
        Err(ParseLyricsError::NoLyrics {
            format: LyricFormat::Srt,
            ..
        })
    ));
    let xml = r#"<!DOCTYPE tt [<!ENTITY xxe SYSTEM "file:///unavailable">]><tt><body><p>&xxe;</p></body></tt>"#;
    assert!(matches!(
        Timeline::parse_with_format(xml, LyricFormat::Ttml),
        Err(ParseLyricsError::Document {
            format: LyricFormat::Ttml,
            ..
        })
    ));
}

#[test]
fn cli_selects_by_extension_and_accepts_an_override() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("lyrics.SRT");
    let output = dir.path().join("lyrics.mp4");
    std::fs::write(&input, "<tt/>").unwrap();

    for (args, message) in [
        (&[][..], "SRT has no usable lyrics"),
        (&["--format", "ttml"][..], "TTML: missing TTML body"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_arpeggio"))
            .arg("render")
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(message));
    }
    assert!(!output.exists());
}

fn span(byte_start: usize, offset_ms: i64) -> Syllable {
    Syllable {
        byte_start,
        offset_ms,
    }
}
