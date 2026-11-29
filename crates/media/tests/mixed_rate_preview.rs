use anyhow::{ensure, Context, Result};
use cv_core::editor::{frame_tick, AssetKind, Canvas, Framing, Project, Span, TICKS_PER_SECOND as S};
use cv_media::{
    editor::{self, RenderControl},
    h264::{annexb_to_avcc, build_avcc},
    mf::{
        h264::{EncoderChoice, EncoderConfig, RateControl, VideoEncoder},
        h264dec::nv12_to_rgb,
    },
    mp4::{flat::FlatWriter, reader::Mp4Reader, Codec, SampleRef, TrackSpec},
    thumb::frame_at_time,
};
use std::{fs, path::{Path, PathBuf}, time::Instant};

const SOURCE_WIDTH: u32 = 160;
const SOURCE_HEIGHT: u32 = 96;
const WIDTH: u32 = 180;
const HEIGHT: u32 = 320;
const SOURCE_FRAMES: u32 = 120;

fn write_numbered_source(path: &Path, rate: u32, step: u32) -> Result<()> {
    let nominal_rate = rate.div_ceil(step);
    let mut encoder = VideoEncoder::new(None, EncoderConfig {
        width: SOURCE_WIDTH,
        height: SOURCE_HEIGHT,
        fps: nominal_rate,
        gop: nominal_rate,
        rate: RateControl::Cbr { kbps: 700 },
        choice: EncoderChoice::Software,
        realtime: false,
    })?;
    let area = (SOURCE_WIDTH * SOURCE_HEIGHT) as usize;
    let mut packets = Vec::new();
    for n in 0..SOURCE_FRAMES {
        let mut pixels = vec![128; area * 3 / 2];
        pixels[..area].fill(65);
        for bit in 0..7 {
            if n & (1 << bit) != 0 {
                let left = 109 + bit * 7;
                for y in 30..42 {
                    let start = (y * SOURCE_WIDTH + left) as usize;
                    pixels[start..start + 6].fill(225);
                }
            }
        }
        packets.extend(encoder.encode_cpu(
            &pixels, frame_tick(u64::from(n), nominal_rate) as i64, n % nominal_rate == 0,
        )?);
    }
    packets.extend(encoder.finish()?);
    assert_eq!(packets.len(), SOURCE_FRAMES as usize);

    let first = annexb_to_avcc(&packets[0].data);
    let avcc = build_avcc(first.sps.as_deref().context("Missing SPS")?,
        first.pps.as_deref().context("Missing PPS")?);
    let mut writer = FlatWriter::new(path, &[TrackSpec {
        id: 1,
        timescale: rate,
        codec: Codec::h264_bt709(avcc),
        width: SOURCE_WIDTH.try_into()?,
        height: SOURCE_HEIGHT.try_into()?,
        name: "Numbered source".into(),
        enabled: true,
        default_duration: step,
    }], 0)?;
    for packet in packets {
        let sample = annexb_to_avcc(&packet.data);
        writer.add(0, &SampleRef {
            data: &sample.data, duration: step, sync: sample.idr, cts: 0,
        })?;
    }
    writer.finish(path, None)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Picture {
    Before,
    Video(u32),
    After,
}

fn identify(rgb: impl Fn(u32, u32) -> [u8; 3]) -> Picture {
    let [red, green, blue] = rgb(WIDTH / 2, HEIGHT / 2);
    if red > green.saturating_mul(2) && red > 120 {
        return Picture::Before;
    }
    if blue > red.saturating_add(65) {
        return Picture::After;
    }

    // Right-aligned Fill shows the final 54 source columns, x=106..160.
    let mut number = 0;
    for bit in 0..7 {
        let x = (112 + bit * 7 - 106) * WIDTH / 54;
        let y = 36 * HEIGHT / SOURCE_HEIGHT;
        if rgb(x, y).iter().map(|&channel| u16::from(channel)).sum::<u16>() > 420 {
            number |= 1 << bit;
        }
    }
    Picture::Video(number)
}

#[test]
#[ignore = "uses native Windows encoding and mixed-rate composed thumbnail decoding"]
fn mixed_rate_framed_thumbnails_match_export_across_cuts() -> Result<()> {
    let work = tempfile::tempdir()?;
    for (rate, step, fps, source_in, first, after) in [
        (25, 1, 24, 0, 30, 132),
        (30_000, 1001, 24, S / 5, 12, 60),
        (24_000, 1001, 30, S / 5, 15, 75),
    ] {
        let directory = work.path().join(format!("{rate}-{step}-to-{fps}"));
        fs::create_dir(&directory)?;
        let source = directory.join("source.mp4");
        write_numbered_source(&source, rate, step)?;
        let original = fs::read(&source)?;

        let mut project = Project::default();
        project.canvas = Canvas { width: WIDTH, height: HEIGHT, fps };
        let first_tick = frame_tick(first, fps);
        let after_tick = frame_tick(after, fps);
        project.color([180, 20, 80], first_tick)?;
        let info = editor::probe(&source)?;
        assert_eq!(info.fps_milli, Some((rate * 1000 + step / 2) / step));
        let id = project.import(source.clone(), info)?;
        project.append(id)?;
        project.shots[1].range = Span { start: source_in, end: source_in + after_tick - first_tick };
        project.shots[1].visual_transform.framing = Framing::Fill { horizontal: 100, vertical: 50 };
        project.color([40, 60, 190], S / 6)?;
        let saved = directory.join("render.cvproj");
        project.save(&saved)?;
        let project = Project::load(&saved)?;
        let output = directory.join("published.mp4");
        editor::render(&project, &output, &RenderControl::default())?;
        let reader = Mp4Reader::open(&output)?;
        let track = reader.video().context("Missing exported video")?;

        for index in [first - 1, first, first + 1, first + 26, after - 2, after - 1, after, after + 1] {
            let tick = frame_tick(index, fps);
            let preview = editor::thumbnail(&project, tick, WIDTH, HEIGHT)?;
            let preview = identify(|x, y| preview.get_pixel(x, y).0[..3].try_into().unwrap());
            let (export, sample_start) = frame_at_time(&reader, track, (index as f64 + 0.25) / f64::from(fps))?;
            assert!((sample_start * f64::from(fps) - index as f64).abs() < 1e-7);
            let export = nv12_to_rgb(&export, 0);
            let export = identify(|x, y| export.get_pixel(x, y).0);
            eprintln!("{rate}/{step} → {fps} frame #{}: {preview:?} vs {export:?}", index + 1);
            let expected = match index {
                k if k < first => Picture::Before,
                k if k >= after => Picture::After,
                k => {
                    let time = source_in + frame_tick(k, fps) - first_tick;
                    let scale = u64::from(rate);
                    // Project time is stored in rounded 100 ns ticks. Use the
                    // source frame whose rounded presentation start owns it.
                    let frame = ((time + 1) * scale - 1 - scale / 2) / (S * u64::from(step));
                    Picture::Video(frame as u32)
                }
            };
            assert_eq!(export, expected, "{rate}/{step} → {fps} exported frame #{}", index + 1);
            assert_eq!(preview, expected, "{rate}/{step} → {fps} previewed frame #{}", index + 1);
        }
        assert_eq!(fs::read(&source)?, original);
    }
    Ok(())
}


#[test]
#[ignore = "requires the preserved synthetic sports-vertical review fixture"]
fn last_court_frame_matches_the_sports_vertical_export() -> Result<()> {
    let fixture = std::env::var_os("CLIPVAULT_EDITOR_REVIEW_FIXTURES")
        .context("Set CLIPVAULT_EDITOR_REVIEW_FIXTURES to the sports-vertical review folder")?;
    let output = std::path::PathBuf::from(fixture).join("output");
    let project = Project::load(&output.join("Finals Vertical.cvproj"))?;
    assert_eq!(project.canvas, Canvas { width: 1080, height: 1920, fps: 24 });
    let reader = Mp4Reader::open(&output.join("Finals Vertical.mp4"))?;
    let track = reader.video().context("Missing reviewed video")?;

    let counter = |frame: &image::RgbaImage| {
        let scaled = image::imageops::resize(frame, 108, 192, image::imageops::FilterType::Triangle);
        let [r, g, _, _] = scaled.get_pixel(54, 96).0;
        if g <= r { return None; }
        const SEGMENTS: [(u32, u32); 7] = [(2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4)];
        const DIGITS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
        let mut number = 0;
        for digit in 0..3 {
            let mut mask = 0;
            for (bit, (x, y)) in SEGMENTS.into_iter().enumerate() {
                let pixel = scaled.get_pixel(43 + (digit * 7 + x) * 2, 8 + y * 2);
                if pixel.0[..3].iter().map(|&v| u16::from(v)).sum::<u16>() > 405 {
                    mask |= 1 << bit;
                }
            }
            number = number * 10 + DIGITS.iter().position(|&digit| digit == mask)? as u32;
        }
        Some(number)
    };
    for (ordinal, expected) in [(30, None), (31, Some(0)), (131, Some(104)), (132, Some(105)), (133, None)] {
        let index = ordinal - 1;
        let preview = editor::thumbnail(&project, frame_tick(index, 24), 360, 640)?;
        let (export, _) = frame_at_time(&reader, track, (index as f64 + 0.25) / 24.0)?;
        let export = image::DynamicImage::ImageRgb8(nv12_to_rgb(&export, 0)).into_rgba8();
        let (preview, export) = (counter(&preview), counter(&export));
        eprintln!("Sports vertical frame #{ordinal}: preview {preview:?}, export {export:?}");
        assert_eq!(export, expected, "sports vertical exported frame #{ordinal}");
        assert_eq!(preview, expected, "sports vertical previewed frame #{ordinal}");
    }
    Ok(())
}

#[test]
#[ignore = "uses native Windows encoding and the composed render, playback, and scrub paths"]
fn mixed_project_keeps_aligned_same_rate_pictures_after_a_split() -> Result<()> {
    let work = tempfile::tempdir()?;
    let mut project = Project::default();
    project.canvas = Canvas { width: WIDTH, height: HEIGHT, fps: 24 };
    project.color([180, 20, 80], frame_tick(1, 24))?;
    for rate in [24, 25] {
        let source = work.path().join(format!("source-{rate}.mp4"));
        write_numbered_source(&source, rate, 1)?;
        let info = editor::probe(&source)?;
        let asset = project.import(source, info)?;
        project.append(asset)?;
        let shot = project.shots.last_mut().context("Missing numbered shot")?;
        shot.range.end = S;
        shot.visual_transform.framing = Framing::Fill { horizontal: 100, vertical: 50 };
    }

    let shot = project.shots[1].id;
    for (name, split) in [("whole", None), ("off-grid-split", Some(frame_tick(2, 24) + 1)),
        ("grid-split", Some(frame_tick(2, 24)))] {
        let mut project = project.clone();
        if let Some(at) = split { project.split(shot, at)?; }
        let export_path = work.path().join(format!("{name}-export.mp4"));
        editor::render(&project, &export_path, &RenderControl::default())?;
        let export = Mp4Reader::open(&export_path)?;
        let track = export.video().context("Missing export video")?;
        let proxy_path = work.path().join(format!("{name}-proxy.mp4"));
        let control = RenderControl::default();
        let prepared = editor::PreparedPreviewWindow::new(&project, frame_tick(2, 24), &control)?;
        assert_eq!(prepared.start(), frame_tick(2, 24));
        assert_eq!(prepared.lead_in(), 0);
        prepared.render(frame_tick(25, 24), &proxy_path, &control)?;
        let proxy = Mp4Reader::open(&proxy_path)?;
        let proxy_track = proxy.video().context("Missing preview video")?;
        for frame in 1..25 {
            let expected = Picture::Video((frame - 1) as u32);
            let at = frame_tick(frame, 24);
            let paused = editor::thumbnail(&project, at, WIDTH, HEIGHT)?;
            assert_eq!(identify(|x,y| paused.get_pixel(x,y).0[..3].try_into().unwrap()),
                expected, "{name} paused picture {frame}");
            let (decoded, _) = frame_at_time(&export, track, (frame as f64 + 0.25) / 24.0)?;
            let rgb = nv12_to_rgb(&decoded, 0);
            assert_eq!(identify(|x,y| rgb.get_pixel(x,y).0), expected, "{name} exported picture {frame}");
            if frame >= 2 {
                let (decoded, _) = frame_at_time(&proxy, proxy_track, ((frame - 2) as f64 + 0.25) / 24.0)?;
                let rgb = nv12_to_rgb(&decoded, 0);
                assert_eq!(identify(|x,y| rgb.get_pixel(x,y).0), expected, "{name} proxy picture {frame}");
            }
        }
    }
    Ok(())
}

fn scoreboard_project() -> Result<Project> {
    let inputs = PathBuf::from(std::env::var_os("CLIPVAULT_EDITOR_INPUTS")
        .context("Set CLIPVAULT_EDITOR_INPUTS to the generated editor kit's inputs directory")?);
    let inputs = inputs.canonicalize()
        .with_context(|| format!("Open the generated editor inputs at {}", inputs.display()))?;
    let mut project = Project::default();
    project.canvas = Canvas { width: 1080, height: 1920, fps: 24 };
    for (name, kind, width, height, range) in [
        ("Landscape alignment.png", AssetKind::Image, 640, 360, Span { start: 0, end: 15_000_000 }),
        ("Court wide.mp4", AssetKind::Video, 320, 192, Span { start: 12_500_000, end: 65_000_000 }),
        ("Frame counter.mp4", AssetKind::Video, 320, 192, Span { start: 0, end: 40_000_000 }),
        ("Portrait alignment.png", AssetKind::Image, 360, 640, Span { start: 0, end: 17_500_000 }),
    ] {
        let path = inputs.join(name).canonicalize()
            .with_context(|| format!("Find {name} in the generated editor kit"))?;
        ensure!(path.starts_with(&inputs) && path.is_file(), "The generated input {name} must be a file inside the editor kit");
        let info = editor::probe(&path)?;
        let fps = (kind == AssetKind::Video).then_some(25_000);
        ensure!((info.kind, info.width, info.height, info.fps_milli) == (kind, width, height, fps),
            "{name} does not match the generated scoreboard fixture");
        let asset = project.import(path, info)?;
        project.append(asset)?;
        project.shots.last_mut().context("Missing scoreboard shot")?.range = range;
    }
    project.validate()?;
    Ok(project)
}

/// Generate the inputs with scripts/make-editor-inputs.ps1, then use
/// scripts/check-scoreboard-cadence.py to verify the rendered evidence.
#[test]
#[ignore = "requires the synthetic editor kit and native Windows media"]
fn render_scoreboard_cadence_acceptance_artifacts() -> Result<()> {
    let project = scoreboard_project()?;
    let working = tempfile::Builder::new().prefix("clipvault-scoreboard-").tempdir()?;
    let path = working.path();
    let control = RenderControl::default();
    let now = Instant::now();
    editor::render(&project, &path.join("scoreboard.mp4"), &control)?;
    eprintln!("Full 1080×1920 scoreboard render: {:?}", now.elapsed());
    for (first, end) in [(33, 63), (120, 165), (210, 240), (237, 264)] {
        let window = Span { start: frame_tick(first, 24), end: frame_tick(end, 24) };
        let now = Instant::now();
        editor::render_preview_window(&project, window, &path.join(format!("proxy-{first}.mp4")), &RenderControl::default())?;
        eprintln!("Playback window {first}..{end}: {:?}", now.elapsed());
    }
    for frame in 36..258 {
        let preview = editor::thumbnail(&project, frame_tick(frame, 24), 360, 640)?;
        preview.save(path.join(format!("paused-{frame}.png")))?;
    }

    let mut off_grid = project.clone();
    off_grid.shots[0].range.end += 170_000;
    off_grid.shots[3].range.end -= 170_000;
    editor::render(&off_grid, &path.join("off-grid.mp4"), &RenderControl::default())?;
    let court = off_grid.shots[1].id;
    off_grid.split(court, 30_957_142)?;
    editor::render(&off_grid, &path.join("off-grid-split.mp4"), &RenderControl::default())?;
    eprintln!("Candidate QA outputs: {}", working.keep().display());
    Ok(())
}

#[test]
#[ignore = "requires the synthetic scoreboard, synthetic legacy B-frame fixture and native Windows media"]
fn render_scoreboard_with_legacy_fallback_artifacts() -> Result<()> {
    ensure!(std::env::var_os("CLIPVAULT_DATA_DIR").is_some_and(|path| !path.is_empty()),
        "Set CLIPVAULT_DATA_DIR to an isolated scratch profile");
    let mut project = scoreboard_project()?;
    let legacy = PathBuf::from(std::env::var_os("CLIPVAULT_SYNTHETIC_LEGACY_BFRAMES")
        .context("Set CLIPVAULT_SYNTHETIC_LEGACY_BFRAMES to the synthetic legacy source.mp4")?)
        .canonicalize()?;
    let reader = Mp4Reader::open(&legacy)?;
    let track = reader.video().context("Missing synthetic legacy video")?;
    ensure!(!reader.is_fragmented() && reader.tracks[track].edit.is_some()
        && reader.samples(track, 0, u64::MAX)?.iter().any(|sample| sample.cts != 0),
        "The legacy fixture needs a flat AVC track with an edit list and composition offsets");
    let info = editor::probe(&legacy)?;
    assert_eq!((info.kind, info.width, info.height, info.fps_milli),
        (AssetKind::Video, 320, 180, Some(25_000)));
    assert_eq!(project.duration(), frame_tick(300, 24));
    let id = project.import(legacy, info)?;
    project.append(id)?;
    let trim = Span { start: 12_500_000, end: 27_500_000 };
    project.shots.last_mut().context("Missing legacy shot")?.range = trim;
    let mut native = project.clone();
    // Keep the same still-to-video slip and original source trim in the
    // control. No eligible video appears in this composition.
    drop(native.shots.drain(..3));

    let working = tempfile::Builder::new().prefix("clipvault-scoreboard-legacy-").tempdir()?;
    let path = working.path();
    let control = RenderControl::default();
    editor::render(&native, &path.join("native-control.mp4"), &RenderControl::default())?;
    editor::render(&project, &path.join("mixed-export.mp4"), &RenderControl::default())?;
    for (name, first, end) in [("early", 120, 165), ("crossing", 239, 324)] {
        let start = frame_tick(first, 24);
        let prepared = editor::PreparedPreviewWindow::new(&project, start, &control)?;
        assert_eq!((prepared.start(), prepared.lead_in()), (start, 0));
        prepared.render(frame_tick(end, 24), &path.join(format!("mixed-{name}.mp4")), &control)?;
    }
    for frame in 36..324 {
        editor::thumbnail(&project, frame_tick(frame, 24), 360, 640)?
            .save(path.join(format!("mixed-paused-{frame}.png")))?;
    }
    for frame in 42..66 {
        editor::thumbnail(&native, frame_tick(frame, 24), 360, 640)?
            .save(path.join(format!("native-paused-{frame}.png")))?;
    }
    eprintln!("Mixed-input candidate QA outputs: {}", working.keep().display());
    Ok(())
}
