use std::process::Command;

use serde_json::Value;

fn output(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

#[test]
#[ignore = "requires FFmpeg with libx264 and FFprobe"]
fn exports_the_fixture_with_and_without_a_soundtrack() {
    let dir = tempfile::tempdir().unwrap();
    let track = dir.path().join("track.flac");
    output(
        Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=sample_rate=48000:duration=6.137",
            ])
            .arg(&track),
    );

    for (name, soundtrack, duration) in [("silent", false, 7.0), ("soundtrack", true, 6.137)] {
        let movie = dir.path().join(format!("{name}.mp4"));
        let mut render = Command::new(env!("CARGO_BIN_EXE_arpeggio"));
        render
            .args(["render", "fixtures/chorus.lrc", "-o"])
            .arg(&movie);
        if soundtrack {
            render.arg("--audio").arg(&track);
        }
        output(&mut render);

        let probe: Value = serde_json::from_slice(&output(
            Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_streams",
                    "-show_format",
                    "-of",
                    "json",
                ])
                .arg(&movie),
        ))
        .unwrap();
        let streams = probe["streams"].as_array().unwrap();
        assert_eq!(streams.len(), if soundtrack { 2 } else { 1 });
        assert_eq!(streams[0]["codec_name"], "h264");
        assert_eq!(streams[0]["pix_fmt"], "yuv420p");
        assert_eq!(streams[0]["avg_frame_rate"], "60/1");
        assert_eq!(streams[0]["width"], 1920);
        assert_eq!(streams[0]["height"], 1080);
        assert_eq!(probe["format"]["tags"]["title"], "After the Signal");
        assert_eq!(probe["format"]["tags"]["artist"], "Arpeggio Demo");
        let actual_duration: f64 = probe["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((actual_duration - duration).abs() < 1.0 / 60.0);
        if soundtrack {
            assert_eq!(streams[1]["codec_name"], "aac");
            let audio_duration: f64 = streams[1]["duration"].as_str().unwrap().parse().unwrap();
            assert!((audio_duration - duration).abs() < 0.002);
        }
    }
}

#[test]
#[ignore = "requires FFmpeg with libx264 and FFprobe"]
fn silent_srt_export_stops_at_the_final_caption_end() {
    let dir = tempfile::tempdir().unwrap();
    let movie = dir.path().join("captions.mp4");
    output(
        Command::new(env!("CARGO_BIN_EXE_arpeggio"))
            .args(["render", "fixtures/chorus.srt", "-o"])
            .arg(&movie),
    );
    let probe: Value = serde_json::from_slice(&output(
        Command::new("ffprobe")
            .args(["-v", "error", "-show_format", "-of", "json"])
            .arg(&movie),
    ))
    .unwrap();
    assert_eq!(probe["format"]["duration"], "0.600000");
}
