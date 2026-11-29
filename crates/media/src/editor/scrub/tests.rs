
use super::*;
use crate::editor::{thumbnail, thumbnail_winrt};
use cv_core::editor::{Framing, Rotation};
use std::{fs, path::{Path, PathBuf}, process::Command, time::Instant};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
const LEFT: u64 = 17_600_000;
const RIGHT: u64 = 18_000_000;
const AFTER: u64 = 18_400_000;

#[test]
fn captioned_color_cards_scrub_directly_across_picture_and_text_boundaries() -> Result<()> {
    let mut project = Project::default();
    project.canvas = cv_core::editor::Canvas { width: WIDTH, height: HEIGHT, fps: 25 };
    let first = [91, 137, 163];
    let second = [149, 104, 80];
    project.color(first, TICKS_PER_SECOND)?;
    project.color(second, TICKS_PER_SECOND)?;
    let frame = TICKS_PER_SECOND / 25;
    project.caption("Café\nSecond line".into(), Span { start: 24 * frame, end: 26 * frame })?;
    let mut direct = Vec::new();
    let mut composed = Vec::new();
    for (index, expected, caption) in [(23, first, false), (24, first, true), (25, second, true), (26, second, false)] {
        let at = index * frame;
        assert!(picture(&project, at, WIDTH, HEIGHT)?.is_some(), "matte must use direct preview");
        let started = Instant::now();
        let image = thumbnail(&project, at, WIDTH, HEIGHT)?;
        direct.push(started.elapsed().as_secs_f64() * 1000.0);
        let started = Instant::now();
        let reference = thumbnail_winrt(&project, at, WIDTH, HEIGHT)?;
        composed.push(started.elapsed().as_secs_f64() * 1000.0);
        let matte = [expected[0], expected[1], expected[2], 255];
        assert_eq!(image.get_pixel(0, 0).0, matte);
        for (a, b) in reference.get_pixel(10, 10).0.into_iter().zip(matte) {
            assert!(a.abs_diff(b) <= 5, "reference matte at {index}: {a} vs {b}");
        }
        let has_text = |frame: &RgbaImage| frame.pixels().filter(|p| p.0[..3].iter().all(|&v| v > 200)).count() > 15;
        assert_eq!(has_text(&image), caption, "direct frame {index}");
        assert_eq!(has_text(&reference), caption, "composed frame {index}");
    }
    eprintln!("Cold 640×360 seeks in ms: direct {direct:?}, Windows composition {composed:?}");
    Ok(())
}

fn fixture() -> Result<(Project, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.clipvault-local/qa/editor-reviews/sports-delivery-two-339d4bfe");
    let project = Project::load(&root.join("output/Center Court Replay.cvproj"))?;
    Ok((project, root))
}

fn fitted_pixel(frame: &RgbaImage, x: u32, y: u32) -> Rgba<u8> {
    // The test pictures have a 320x192 aperture and occupy 600x360 of the preview.
    let (x, y) = if frame.dimensions() == (320, 192) {
        (x, y)
    } else {
        (20 + (2 * x + 1) * 15 / 16, (2 * y + 1) * 15 / 16)
    };
    *frame.get_pixel(x, y)
}

fn number(frame: &RgbaImage) -> Option<u32> {
    const DIGITS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
    let mut number = 0;
    for digit in 0..3 {
        let mut bits = 0;
        for (bit, (x, y)) in [(2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4)]
            .into_iter().enumerate()
        {
            let [r, g, b, _] = fitted_pixel(frame, 255 + (digit * 7 + x) * 2, 8 + y * 2).0;
            if u16::from(r) + u16::from(g) + u16::from(b) > 405 {
                bits |= 1 << bit;
            }
        }
        let value = DIGITS.iter().position(|&known| known == bits)?;
        number = number * 10 + value as u32;
    }
    Some(number)
}

fn ffmpeg(source: &Path, index: u32) -> Result<RgbaImage> {
    let binary = std::env::var_os("CLIPVAULT_EDITOR_FFMPEG")
        .expect("Set CLIPVAULT_EDITOR_FFMPEG to the independent decoder");
    let output = Command::new(binary)
        .args(["-hide_banner", "-loglevel", "error", "-i"]).arg(source)
        .args(["-map", "0:v:0", "-vf", &format!(r"select=eq(n\,{index})"),
            "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "pipe:1"])
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(image::load_from_memory(&output.stdout)?.to_rgba8())
}

#[test]
#[ignore = "Uses the local two-angle fixture and independent FFmpeg decoder"]
fn direct_angle_join_matches_independent_source_frames() -> Result<()> {
    let (project, _) = fixture()?;
    for (time, asset, index) in [(LEFT, 0, 69), (RIGHT, 1, 70), (AFTER, 1, 71), (LEFT, 0, 69)] {
        let reference = ffmpeg(&project.assets[asset].path, index)?;
        assert_eq!(number(&reference), Some(index));
        assert!(picture(&project, time, WIDTH, HEIGHT)?.is_some(), "at {time}");
        let frame = thumbnail(&project, time, WIDTH, HEIGHT)?;
        assert_eq!(number(&frame), Some(index), "at {time}");
        assert_eq!(*frame.get_pixel(2, 180), Rgba([0, 0, 0, 255]));
        assert_eq!(*frame.get_pixel(637, 180), Rgba([0, 0, 0, 255]));
        for (x, y) in [(100, 25), (79, 140), (170, 72), (281, 160)] {
            let actual = fitted_pixel(&frame, x, y).0;
            let expected = reference.get_pixel(x, y).0;
            for (left, right) in actual.into_iter().zip(expected) {
                assert!(left.abs_diff(right) <= 5, "at {time}: {x},{y} {actual:?} {expected:?}");
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "Uses the local two-angle fixture"]
fn uncertain_scrubs_fall_back_with_legacy_tail_guard() -> Result<()> {
    let (project, root) = fixture()?;
    assert!(picture(&project, LEFT + 200_000, WIDTH, HEIGHT)?.is_none());
    assert!(picture(&project, RIGHT - 1, WIDTH, HEIGHT)?.is_none());
    assert!(picture(&project, LEFT, WIDTH, HEIGHT - 20)?.is_none());
    let mut altered = project.clone();
    altered.shots[0].visual_transform.rotation = Rotation::Clockwise90;
    assert!(picture(&altered, LEFT, WIDTH, HEIGHT)?.is_none());
    altered.shots[0].visual_transform.rotation = Rotation::None;
    altered.shots[0].visual_transform.framing = Framing::Fill { horizontal: 50, vertical: 50 };
    assert!(picture(&altered, LEFT, WIDTH, HEIGHT)?.is_none());

    // A legacy project can still extend the visual range over an audio-only tail.
    let mut legacy = project.clone();
    let source_end = legacy.assets[0].info.duration;
    legacy.assets[0].info.duration += 100_000;
    legacy.shots[0].range.end = source_end + 100_000;
    let tail = source_end - legacy.shots[0].range.start;
    legacy.validate()?;
    assert!(picture(&legacy, tail, WIDTH, HEIGHT)?.is_none());
    assert!(super::super::past_source_picture(&legacy, tail));

    let work = tempfile::tempdir_in(root)?;
    let original = fs::read(&project.assets[0].path)?;
    for tag in [b"pasp", b"colr", b"tkhd", b"mvhd", b"tapt", b"aperture".as_slice()] {
        let mut bytes = original.clone();
        let find = |tag: &[u8]| original.windows(tag.len()).position(|item| item == tag).unwrap();
        match tag {
            b"pasp" => bytes[find(tag) + 7] = 2,
            b"colr" => bytes[find(tag) + 14] = 0x80,
            b"tapt" => {
                // Insert an aperture box and keep the clip's chunk offsets valid.
                let trak = find(b"trak") - 4;
                let moov = find(b"moov") - 4;
                let read_u32 = |at| u32::from_be_bytes(original[at..at + 4].try_into().unwrap());
                let end = trak + read_u32(trak) as usize;
                for (table, tag) in original[..find(b"mdat")].windows(4).enumerate() {
                    if tag == b"stco" {
                        let entries = read_u32(table + 8) as usize;
                        for at in (table + 12..table + 12 + entries * 4).step_by(4) {
                            bytes[at..at + 4].copy_from_slice(&(read_u32(at) + 8).to_be_bytes());
                        }
                    }
                }
                bytes.splice(end..end, *b"\x00\x00\x00\x08tapt");
                for at in [trak, moov] {
                    bytes[at..at + 4].copy_from_slice(&(read_u32(at) + 8).to_be_bytes());
                }
            }
            b"tkhd" | b"mvhd" => {
                let body = find(tag) + 4;
                let offset = if tag == b"tkhd" { 40 } else { 36 };
                let matrix = body + offset + if bytes[body] == 1 { 12 } else { 0 };
                bytes[matrix + 1] = 0;
            }
            _ => {
                let at = find(b"pasp");
                bytes[at..at + 4].copy_from_slice(b"clap");
            }
        }
        let path = work.path().join("variant.mp4");
        fs::write(&path, bytes)?;
        altered = project.clone();
        assert!(Mp4Reader::open(&path)?.editor_scrub_track().is_none(), "{tag:?}");
        altered.assets[0].path = path;
        assert!(picture(&altered, LEFT, WIDTH, HEIGHT)?.is_none(), "{tag:?}");
    }
    Ok(())
}

fn benchmark(label: &str, preview: fn(&Project, u64, u32, u32) -> Result<RgbaImage>) -> Result<()> {
    let (project, _) = fixture()?;
    let now = Instant::now();
    let initial = preview(&project, 0, WIDTH, HEIGHT)?;
    let cold = now.elapsed();
    let mut times = Vec::new();
    let mut counters = Vec::new();
    for time in [LEFT, RIGHT, LEFT, RIGHT, LEFT, RIGHT, LEFT, RIGHT] {
        let now = Instant::now();
        let frame = preview(&project, time, WIDTH, HEIGHT)?;
        times.push(now.elapsed());
        counters.push(number(&frame));
    }
    times.sort_unstable();
    eprintln!("{label}: initial {cold:?} (frame {:?}), stepped median {:?}, slowest {:?}, counters {counters:?}",
        number(&initial), times[times.len() / 2], times.last().unwrap());
    Ok(())
}

#[test]
#[ignore = "Measures the unchanged Windows composition path with the local two-angle fixture"]
fn bench_winrt_angle_join() -> Result<()> {
    benchmark("WinRT", thumbnail_winrt)
}

#[test]
#[ignore = "Measures the editor preview with the local two-angle fixture"]
fn bench_direct_angle_join() -> Result<()> {
    benchmark("Direct", thumbnail)
}

#[test]
fn source_version_changes_when_a_file_grows_or_is_replaced() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("clip.mp4");
    let original = File::create(&path)?;
    original.set_len(32)?;
    let first = file_version(&original).unwrap();
    assert_eq!(file_version(&File::open(&path)?), Some(first));

    original.set_len(64)?;
    let grown = file_version(&original).unwrap();
    assert_ne!(first, grown);
    fs::rename(&path, scratch.path().join("old.mp4"))?;
    let replacement = File::create(&path)?;
    replacement.set_len(64)?;
    assert_ne!(file_version(&replacement), Some(grown));
    assert_eq!(file_version(&original), Some(grown));
    Ok(())
}

#[test]
fn cadence_probes_inspect_each_exact_path_once_per_request() {
    let paths: Vec<_> = (0..17).map(|index| PathBuf::from(format!("camera-{index}.mp4"))).collect();
    let grid = NativeGrid { step: 1, scale: 25, count: 250 };
    let inspect = |path: &Path| (path != paths[16].as_path()).then_some(CadenceRecord::Conforming(grid));
    for _ in 0..2 {
        let mut probes = CadenceProbes::default();
        let mut calls = 0;
        for path in paths.iter().cycle().take(100) {
            let outcome = probes.get_or_probe(path, |path| {
                calls += 1;
                inspect(path)
            });
            assert_eq!(outcome, inspect(path));
        }
        assert_eq!(calls, paths.len());
    }
}

#[test]
fn a_new_cadence_request_reopens_a_missing_or_replaced_source() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("camera.mp4");
    // Drive the memo through real file opens and versions without MP4 decoding.
    let inspect = |path: &Path| {
        let file = File::open(path).ok()?;
        let version = file_version(&file)?;
        let count = usize::try_from((u64::from(version[3]) << 32) | u64::from(version[4])).ok()?;
        Some(CadenceRecord::Conforming(NativeGrid { step: 1, scale: 25, count }))
    };
    let mut missing = CadenceProbes::default();
    assert_eq!(missing.get_or_probe(&path, inspect), None);
    File::create(&path)?.set_len(25)?;
    assert_eq!(missing.get_or_probe(&path, inspect), None);
    let count = |record: Option<CadenceRecord>| match record {
        Some(CadenceRecord::Conforming(grid)) => Some(grid.count),
        _ => None,
    };
    let mut present = CadenceProbes::default();
    assert_eq!(count(present.get_or_probe(&path, inspect)), Some(25));

    fs::rename(&path, scratch.path().join("original.mp4"))?;
    File::create(&path)?.set_len(50)?;
    assert_eq!(count(present.get_or_probe(&path, inspect)), Some(25));
    assert_eq!(count(CadenceProbes::default().get_or_probe(&path, inspect)), Some(50));
    Ok(())
}

#[test]
fn reused_cadence_preserves_each_cut_and_allows_an_exact_flat_native_join() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let mut project = Project::default();
    project.canvas.fps = 24;
    let video = cv_core::editor::AssetInfo {
        kind: AssetKind::Video,
        fps_milli: Some(25_000),
        duration: 3 * TICKS_PER_SECOND,
        width: 160,
        height: 96,
    };
    let asset = project.import(scratch.path().join("camera.mp4"), video)?;
    let first = project.append(asset)?;
    project.shots.last_mut().unwrap().range.end = TICKS_PER_SECOND;
    project.color([0, 0, 0], TICKS_PER_SECOND)?;
    let second = project.append(asset)?;
    project.shots.last_mut().unwrap().range.start = 2 * TICKS_PER_SECOND;
    let grid = NativeGrid { step: 1, scale: 25, count: 75 };

    let record = CadenceRecord::Conforming(grid);
    {
        let mut probes = CadenceProbes::default();
        let path = &project.asset(asset).unwrap().path;
        assert_eq!(probes.get_or_probe(path, |_| Some(record)), Some(record));
        let plan = ConformedWindow::plan(&project, TICKS_PER_SECOND, &mut probes)
            .expect("one cadence result applies to both disjoint cuts");
        let (first_grid, first_mapping) = plan.picture_shots[&first];
        let (second_grid, second_mapping) = plan.picture_shots[&second];
        assert_eq!(first_mapping.picture_at(first_grid, 0), Some(0));
        assert_eq!(first_mapping.picture_at(first_grid, 24), None);
        assert_eq!(second_mapping.picture_at(second_grid, 48), Some(50));
        assert_eq!(second_mapping.picture_at(second_grid, 72), None);
    }

    let legacy = project.import(scratch.path().join("legacy.mp4"), video)?;
    let legacy_shot = project.append(legacy)?;
    let plan_with_legacy = |project: &Project, start, legacy_cadence| {
        let mut probes = CadenceProbes::default();
        assert_eq!(probes.get_or_probe(&project.asset(asset).unwrap().path, |_| Some(record)), Some(record));
        assert_eq!(probes.get_or_probe(&project.asset(legacy).unwrap().path, |_| legacy_cadence), legacy_cadence);
        ConformedWindow::plan(project, start, &mut probes)
    };
    let native = Some(CadenceRecord::Native { grid: None, flat_avc: true });
    for frame in [0, 1, 2, 70, 71, 72, 73] {
        let start = frame_tick(frame, 24);
        let plan = plan_with_legacy(&project, start, native).expect("exact native cuts can share the render");
        assert_eq!(plan.picture_shots.len(), 2);
        assert!(!plan.picture_shots.contains_key(&legacy_shot));
        if frame <= 72 {
            assert_eq!(plan.local_tick(72, 24), 3 * TICKS_PER_SECOND - start);
        }
    }
    assert!(plan_with_legacy(&project, 0, None).is_none());
    assert!(plan_with_legacy(&project, 0, Some(CadenceRecord::Native { grid: None, flat_avc: false })).is_none());

    let mut off_grid = project.clone();
    off_grid.shots[2].range.end -= 1;
    assert!(plan_with_legacy(&off_grid, 0, native).is_none());
    let mut transformed = project;
    transformed.shots.last_mut().unwrap().visual_transform.rotation = Rotation::Clockwise90;
    assert!(plan_with_legacy(&transformed, 0, native).is_none());
    Ok(())
}
