use anyhow::{Context, Result};
use cv_core::editor::{frame_tick, Canvas, Framing, Project, Span, TICKS_PER_SECOND as S};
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
use std::{fs, path::Path};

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
    for (rate, step, fps, source_in, first, after, expected_last) in [
        (25, 1, 24, 0, 30, 132, Some(105)),
        (30_000, 1001, 24, S / 5, 12, 60, None),
        (24_000, 1001, 30, S / 5, 15, 75, None),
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
                k if k == after - 1 => Picture::Video(expected_last.unwrap_or_else(|| {
                    let Picture::Video(n) = export else { panic!("Missing rendered video at frame #{}", index + 1) };
                    n
                })),
                _ => {
                    assert!(matches!(export, Picture::Video(_)));
                    export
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
