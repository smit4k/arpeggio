use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use arpeggio::{LyricFormat, Renderer, Theme, Timeline, Viewport};
use clap::{Parser, Subcommand};
use serde::Deserialize;

const VIEWPORT: Viewport = Viewport {
    width: 1920,
    height: 1080,
};
const FPS: u64 = 60;

#[derive(Parser)]
#[command(version, about = "Render lyrics to video")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Export a 1080p60 H.264 MP4.
    Render {
        lyrics: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Override the lyric format (lrc, ttml, srt, or qrc).
        #[arg(long)]
        format: Option<LyricFormat>,
        /// Include this audio track and use its duration.
        #[arg(long)]
        audio: Option<PathBuf>,
        /// Read theme settings from a JSON file.
        #[arg(long)]
        theme: Option<PathBuf>,
        /// Load a font file for the theme family or glyph fallback (repeatable).
        #[arg(long)]
        font: Vec<PathBuf>,
    },
}

fn main() -> Result<()> {
    let Action::Render {
        lyrics,
        output,
        format,
        audio,
        theme,
        font,
    } = Cli::parse().command;
    let format = format.unwrap_or_else(|| {
        lyrics
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(|extension| extension.parse().ok())
            .unwrap_or(LyricFormat::Lrc)
    });
    let source = fs::read_to_string(&lyrics).with_context(|| {
        let read_as = if format == LyricFormat::Qrc {
            " as UTF-8 QRC plaintext or decrypted XML"
        } else {
            ""
        };
        format!("reading {}{read_as}", lyrics.display())
    })?;
    let timeline = Timeline::parse_with_format(&source, format)
        .with_context(|| format!("parsing {}", lyrics.display()))?;
    for warning in &timeline.diagnostics {
        eprintln!("{}:{}: {}", lyrics.display(), warning.line, warning.message);
    }
    ensure!(
        !timeline.cues().is_empty(),
        "{format} has no usable lyrics or timestamps"
    );
    let theme = match theme {
        Some(path) => {
            let data = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            serde_json::from_slice(&data).with_context(|| format!("parsing {}", path.display()))?
        }
        None => Theme::default(),
    };
    let fonts = font
        .iter()
        .map(|path| fs::read(path).with_context(|| format!("reading {}", path.display())))
        .collect::<Result<Vec<_>>>()?;
    let audio = audio.map(std::path::absolute).transpose()?;
    let renderer = Renderer::new(&timeline, VIEWPORT, &theme, fonts)?;
    let credits = theme.hide_credits == Some(false)
        && timeline
            .songwriters
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
    let duration = if let Some(path) = audio.as_deref() {
        audio_duration(path)?
    } else if timeline.is_unsynced() {
        let lines = timeline.cues().len() + usize::from(credits);
        let ms = theme
            .passive_scroll_ms()
            .map_or(2_000.0, |ms| ms * lines as f64);
        Duration::try_from_secs_f64(ms / 1_000.0)?
    } else {
        let duration = timeline
            .silent_duration()
            .context("lyrics have no usable timestamps")?;
        if credits {
            duration.max(Duration::from_millis(
                (timeline.credits_time_ms() + 2_000).max(0) as u64,
            ))
        } else {
            duration
        }
    };
    ensure!(
        !duration.is_zero(),
        "lyrics end before a silent video can start"
    );
    export(renderer, &timeline, duration, audio.as_deref(), &output)
}

fn export(
    mut renderer: Renderer,
    timeline: &Timeline,
    duration: Duration,
    audio: Option<&Path>,
    destination: &Path,
) -> Result<()> {
    let destination = std::path::absolute(destination)?;
    ensure!(
        !destination.try_exists()?,
        "{} already exists",
        destination.display()
    );
    let parent = destination
        .parent()
        .context("output has no parent directory")?;
    let scratch = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("creating a temporary video in {}", parent.display()))?
        .into_temp_path();

    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-xerror",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
        &format!("{}x{}", VIEWPORT.width, VIEWPORT.height),
        "-framerate",
        &FPS.to_string(),
        "-i",
        "pipe:0",
    ]);
    if let Some(path) = audio {
        command.arg("-i").arg(path);
    }
    command.args([
        "-map",
        "0:v:0",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "16",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-f",
        "mp4",
    ]);
    if audio.is_some() {
        command.args([
            "-map",
            "1:a:0",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-t",
            &format!("{:.6}", duration.as_secs_f64()),
        ]);
    }
    for (tag, value) in [("title", &timeline.title), ("artist", &timeline.artist)] {
        if let Some(value) = value {
            command.args(["-metadata", &format!("{tag}={value}")]);
        }
    }

    let frame_count =
        u64::try_from((duration.as_nanos() * u128::from(FPS)).div_ceil(1_000_000_000))?;
    let mut child = command
        .arg(scratch.as_os_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("starting FFmpeg")?;
    let written = (|| -> Result<()> {
        let mut pipe = child.stdin.take().context("FFmpeg stdin unavailable")?;
        for frame in 0..frame_count {
            let time = Duration::new(frame / FPS, (frame % FPS * 1_000_000_000 / FPS) as u32);
            pipe.write_all(renderer.frame_at(time).rgba)
                .context("streaming a frame to FFmpeg")?;
        }
        Ok(())
    })();
    let status = child.wait().context("waiting for FFmpeg")?;
    ensure!(status.success(), "FFmpeg exited with {status}");
    written?;
    scratch
        .persist_noclobber(&destination)
        .with_context(|| format!("saving {}", destination.display()))?;
    Ok(())
}

#[derive(Deserialize)]
struct AudioProbe {
    streams: Vec<ProbedDuration>,
    format: ProbedDuration,
}

#[derive(Deserialize)]
struct ProbedDuration {
    duration: Option<String>,
}

fn audio_duration(path: &Path) -> Result<Duration> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=duration:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .context("starting FFprobe")?;
    ensure!(
        output.status.success(),
        "could not probe {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let probe: AudioProbe =
        serde_json::from_slice(&output.stdout).context("reading FFprobe output")?;
    let stream = probe
        .streams
        .first()
        .with_context(|| format!("{} has no audio stream", path.display()))?;
    [&stream.duration, &probe.format.duration]
        .into_iter()
        .flatten()
        .find_map(|value| {
            let duration = Duration::try_from_secs_f64(value.parse().ok()?).ok()?;
            (!duration.is_zero()).then_some(duration)
        })
        .with_context(|| format!("{} has no usable audio duration", path.display()))
}
