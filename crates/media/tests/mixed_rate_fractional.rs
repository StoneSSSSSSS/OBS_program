use anyhow::{Context, Result};
use cv_core::editor::{frame_tick, Canvas, Framing, Project, Span, TICKS_PER_SECOND as S};
use cv_media::{editor, mf::h264dec::nv12_to_rgb, mp4::reader::Mp4Reader, thumb::frame_at_time};
use image::{imageops, RgbImage};
use std::path::PathBuf;

fn court_counter(frame: &RgbImage) -> Option<u32> {
    let frame = imageops::resize(frame, 108, 192, imageops::FilterType::Triangle);
    let [r, g, _] = frame.get_pixel(54, 96).0;
    if g <= r { return None; }
    const SEGMENTS: [(u32, u32); 7] = [(2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4)];
    const DIGITS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
    let mut counter = 0;
    for digit in 0..3 {
        let mut mask = 0;
        for (bit, (x, y)) in SEGMENTS.into_iter().enumerate() {
            let rgb = frame.get_pixel(43 + (digit * 7 + x) * 2, 8 + y * 2).0;
            if rgb.iter().map(|&channel| u16::from(channel)).sum::<u16>() > 405 {
                mask |= 1 << bit;
            }
        }
        counter = counter * 10 + DIGITS.iter().position(|&known| known == mask)? as u32;
    }
    Some(counter)
}

#[test]
#[ignore = "requires the private long fractional fixtures and their native exports"]
fn long_fractional_preview_matches_the_native_export() -> Result<()> {
    let root = std::env::var_os("CLIPVAULT_LONG_FRACTIONAL_FIXTURES")
        .context("Set CLIPVAULT_LONG_FRACTIONAL_FIXTURES to the numbered court fixture folder")?;
    let root = PathBuf::from(root);
    for (source, export, source_fps_milli, fps, first, after, seeks) in [
        ("Court wide 2997 130s.mp4", "long-fractional-export.mp4", 29_970, 24, 30, 3012, [1454, 1455, 1456]),
        ("Court wide 23976 130s.mp4", "second-fractional-export.mp4", 23_976, 30, 36, 3570, [1793, 1794, 1795]),
    ] {
        let input = root.join("fixture/inputs").join(source);
        let mut project = Project::default();
        project.canvas = Canvas { width: 180, height: 320, fps };
        let start = frame_tick(first, fps);
        let end = frame_tick(after, fps);
        project.color([180, 15, 160], start)?;
        let info = editor::probe(&input)?;
        assert_eq!(info.fps_milli, Some(source_fps_milli));
        let id = project.import(input, info)?;
        project.append(id)?;
        project.shots[1].range = Span { start: S / 5, end: S / 5 + end - start };
        project.shots[1].gain = 0.0;
        project.shots[1].visual_transform.framing = Framing::Fill { horizontal: 100, vertical: 50 };
        project.color([105, 60, 210], 2 * S)?;

        let reader = Mp4Reader::open(&root.join("evidence").join(export))?;
        let track = reader.video().context("Missing native reference video")?;
        for index in seeks.into_iter().chain([after - 2, after - 1, after]) {
            let preview = editor::thumbnail(&project, frame_tick(index, fps), 180, 320)?;
            let preview = image::DynamicImage::ImageRgba8(preview).into_rgb8();
            let (exported, _) = frame_at_time(&reader, track, (index as f64 + 0.25) / f64::from(fps))?;
            let actual = court_counter(&preview);
            let expected = court_counter(&nv12_to_rgb(&exported, 0));
            eprintln!("{source_fps_milli}/{fps} #{}: preview {actual:?}, export {expected:?}", index + 1);
            assert_eq!(expected.is_some(), index < after);
            assert_eq!(actual, expected, "project frame #{}", index + 1);
        }
    }
    Ok(())
}
