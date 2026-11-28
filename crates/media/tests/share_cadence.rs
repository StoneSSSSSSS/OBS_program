//! Decode Share output independently to check which pictures actually play.

use anyhow::{ensure, Context, Result};
use cv_core::mixer::GainCurve;
use cv_media::{
    export::{export, ExportJob, VideoOut},
    mp4::reader::Mp4Reader,
};
use std::{path::Path, process::Command, sync::atomic::AtomicBool};

const FRAME_BYTES: usize = 128 * 72;

fn ffmpeg() -> Result<Command> {
    let executable = std::env::var_os("CLIPVAULT_EDITOR_FFMPEG")
        .context("Set CLIPVAULT_EDITOR_FFMPEG to the independent FFmpeg binary")?;
    let mut command = Command::new(executable);
    command.args(["-hide_banner", "-nostdin"]);
    Ok(command)
}

fn decode(path: &Path) -> Result<(Vec<i64>, Vec<u8>)> {
    let result = ffmpeg()?.args(["-copyts", "-i"]).arg(path).args([
        "-map", "0:v:0", "-vf", "showinfo,extractplanes=y", "-fps_mode", "passthrough",
        "-threads", "1", "-f", "rawvideo", "pipe:1",
    ]).output()?;
    let log = String::from_utf8(result.stderr)?;
    ensure!(result.status.success(), "Independent decode failed: {log}");
    let clock: i64 = log.lines().find_map(|line| line.split_once("config in time_base: 1/"))
        .and_then(|(_, rest)| rest.split(',').next()).context("Missing picture clock")?.parse()?;
    let times = log.lines().filter_map(|line| line.split_once(" pts:")).map(|(_, rest)| {
        let tick: i64 = rest.split_whitespace().next().context("Missing picture time")?.parse()?;
        Ok(tick * 1_000_000 / clock)
    }).collect::<Result<Vec<_>>>()?;
    ensure!(result.stdout.len() == times.len() * FRAME_BYTES, "Unexpected picture size");
    Ok((times, result.stdout))
}

#[test]
#[ignore = "requires an FFmpeg binary with libx264 for independent B-frame validation"]
fn share_keeps_reordered_pictures_at_their_presentation_times() -> Result<()> {
    let qa = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.clipvault-local/qa");
    std::fs::create_dir_all(&qa)?;
    let work = tempfile::Builder::new().prefix("share-bframes-").tempdir_in(qa)?;
    let source = work.path().join("source.mp4");
    let generated = ffmpeg()?.args([
        "-loglevel", "error", "-f", "lavfi", "-i",
        "color=s=128x72:r=25:d=3,geq=lum=19+2*N:cb=128:cr=128",
        "-f", "lavfi", "-i", "sine=frequency=420:sample_rate=44100:duration=3",
        "-c:v", "libx264", "-x264-params", "keyint=25:min-keyint=25:scenecut=0:bframes=3:b-adapt=0",
        "-video_track_timescale", "12800", "-c:a", "aac",
    ]).arg(&source).output()?;
    ensure!(generated.status.success(), "Could not make reordered fixture: {}", String::from_utf8_lossy(&generated.stderr));
    let input = Mp4Reader::open(&source)?;
    let video = input.video().context("Missing source video")?;
    assert!(input.samples(video, 0, input.end_ticks(video))?.iter().any(|sample| sample.cts != 0));
    let (source_times, original) = decode(&source)?;
    assert_eq!(source_times, (0..75).map(|frame| frame * 40_000).collect::<Vec<_>>());

    for (label, range, first, stop, start_us) in [
        ("from-zero", Some((0.0, 2.4)), 0, 60, 0),
        ("across-keyframe", Some((0.96, 1.2)), 24, 30, 960_000),
        ("fractional-start", Some((1.295, 1.573)), 32, 40, 1_295_000),
        ("at-end", Some((2.88, 3.0)), 72, 75, 2_880_000),
        ("whole", None, 0, 75, 0),
    ] {
        for (name, video) in [("copy", VideoOut::Copy), ("small", VideoOut::Reencode { kbps: 1500, max_height: 0 })] {
            let dest = work.path().join(format!("{label}-{name}.mp4"));
            let job = ExportJob {
                source: source.clone(), range, gains: vec![GainCurve::constant(1.0)],
                video, audio_kbps: 128, start_ms: None,
            };
            export(&job, &dest, &mut |_| {}, &AtomicBool::new(false))?;
            let output = Mp4Reader::open(&dest)?;
            assert_eq!(output.audio().len(), 1, "{label} {name}");
            let (times, decoded) = decode(&dest)?;
            let desired = &source_times[first..stop];
            assert_eq!(times, desired.iter().map(|&time| (time - start_us).max(0)).collect::<Vec<_>>(),
                       "{label} {name}");
            let expected = &original[first * FRAME_BYTES..stop * FRAME_BYTES];
            if name == "copy" {
                assert!(decoded == expected, "Copied pictures differ in {label}");
            } else {
                for (frame, (actual, source)) in decoded.chunks_exact(FRAME_BYTES)
                    .zip(expected.chunks_exact(FRAME_BYTES)).enumerate() {
                    let mean = |pixels: &[u8]| {
                        pixels.iter().map(|&pixel| u32::from(pixel)).sum::<u32>() as f64 / FRAME_BYTES as f64
                    };
                    assert!((mean(actual) - mean(source)).abs() < 1.0,
                            "Wrong brightness for {label} picture {frame}: {} vs {}", mean(actual), mean(source));
                }
            }
        }
    }
    Ok(())
}
