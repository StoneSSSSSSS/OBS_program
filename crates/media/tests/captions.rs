use anyhow::{ensure, Context, Result};
use cv_core::editor::{Canvas, CaptionPosition, Project, Span, TICKS_PER_SECOND as S};
use cv_media::{mf::h264dec::nv12_to_rgb, mp4::reader::Mp4Reader, thumb::frame_at_time};
use cv_media::editor::{probe, render, thumbnail, RenderControl};
use std::path::PathBuf;


#[test]
#[ignore = "requires a local Windows media profile and native encoders"]
fn subtitle_size_agrees_in_scrub_playback_and_export_without_resizing_titles() -> Result<()> {
    use cv_core::editor::{CaptionSize, OverlayStyle, TitleSize};

    let profile = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    std::fs::create_dir_all(&profile)?;
    let out = tempfile::tempdir_in(profile)?;
    let mut project = Project::default();
    project.canvas = Canvas { width: 640, height: 360, fps: 25 };
    project.caption_position = CaptionPosition::Top;
    project.color([24, 150, 55], 3 * S)?;
    let cue = Span { start: S, end: 2 * S };
    project.caption("Café sur écran.\nWelcome to the café.".into(), cue)?;
    project.timed_text("Title".into(), cue, Some(OverlayStyle { size: TitleSize::Large, ..Default::default() }))?;

    let decode = |path: &std::path::Path, at| -> Result<image::RgbImage> {
        let reader = Mp4Reader::open(path)?;
        let video = reader.video().context("Missing subtitle-size test video")?;
        let (frame, _) = frame_at_time(&reader, video, at as f64 / S as f64 + 0.000001)?;
        Ok(nv12_to_rgb(&frame, 640))
    };
    let white = |pixel: &image::Rgb<u8>| pixel.0.iter().all(|&channel| channel > 180);
    let bands = |img: &image::RgbImage, top, bottom| -> (usize, usize, u32) {
        let mut rows = 0;
        let mut ink = 0;
        let (mut left, mut right) = (540, 100);
        for y in top..bottom {
            let mut row_has_ink = false;
            for x in 100..540 {
                if white(img.get_pixel(x, y)) {
                    left = left.min(x);
                    right = right.max(x + 1);
                    ink += 1;
                    row_has_ink = true;
                }
            }
            rows += usize::from(row_has_ink);
        }
        (rows, ink, right.saturating_sub(left))
    };
    let mut expected_standard = None;
    for size in [CaptionSize::Standard, CaptionSize::Large] {
        project.caption_size = size;
        let main = out.path().join(format!("{size:?}.mp4"));
        render(&project, &main, &RenderControl::default())?;
        let playback = out.path().join(format!("{size:?}-preview.mp4"));
        let offset = S / 2;
        let segment = project.slice(Span { start: offset, end: 5 * S / 2 })?;
        render(&segment, &playback, &RenderControl::default())?;

        let at = 3 * S / 2;
        let paused = image::DynamicImage::ImageRgba8(thumbnail(&project, at, 640, 360)?).to_rgb8();
        let paused_bands = (bands(&paused, 0, 100), bands(&paused, 100, 250));
        assert!(paused_bands.0.0 > 20 && paused_bands.0.1 > 400, "Two subtitle lines have visible glyphs");
        assert!(paused_bands.1.1 > 200, "The title remains visible");
        if let Some((standard_subtitle, standard_title)) = expected_standard {
            let (standard_rows, standard_ink, _) = standard_subtitle;
            assert!(paused_bands.0.0 > standard_rows + 5 && paused_bands.0.1 > standard_ink * 5 / 4);
            assert_eq!(paused_bands.1, standard_title, "Subtitle sizing must preserve title geometry");
        } else {
            expected_standard = Some(paused_bands);
        }

        for (name, picture) in [("playback proxy", decode(&playback, at - offset)?), ("export", decode(&main, at)?)] {
            let subtitle = bands(&picture, 0, 100);
            let title = bands(&picture, 100, 250);
            eprintln!("{size:?} {name}: paused subtitle/title {paused_bands:?}, rendered {subtitle:?}/{title:?}");
            // Native video encoding changes anti-aliased edge intensity. Compare
            // glyph dimensions across routes and check enlargement on the stills.
            assert!(subtitle.0.abs_diff(paused_bands.0.0) < 5 && subtitle.2.abs_diff(paused_bands.0.2) < 8,
                "{name} subtitle dimensions differ for {size:?}");
            assert!(title.0.abs_diff(paused_bands.1.0) < 5 && title.2.abs_diff(paused_bands.1.2) < 8,
                "{name} title dimensions differ for {size:?}");
            assert!(picture.get_pixel(575, 315)[1] > 125, "{name} obscured the lower-right picture");
        }
    }
    Ok(())
}


#[test]
#[ignore = "requires a local Windows media profile and native encoders"]
fn styled_titles_overlay_the_same_shot_and_coexist_with_subtitles() -> Result<()> {
    use cv_core::editor::{frame_tick, OverlayStyle, TitleBacking, TitlePosition, TitleSize};
    let base = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    std::fs::create_dir_all(&base)?;
    let out = tempfile::Builder::new().prefix("overlay-check-").tempdir_in(&base)?;
    let mut project = Project::default();
    project.canvas = Canvas { width: 640, height: 360, fps: 25 };
    project.color([34, 49, 74], 4 * S)?;
    for (start, end, position, size, backing) in [
        (25, 75, TitlePosition::Top, TitleSize::Large, TitleBacking::Black),
        (40, 65, TitlePosition::Center, TitleSize::Small, TitleBacking::None),
    ] {
        let span = Span { start: frame_tick(start, 25), end: frame_tick(end, 25) };
        project.timed_text("EXHIBIT".into(), span, Some(OverlayStyle { position, size, backing, ..Default::default() }))?;
    }
    project.caption("Sous-titre".into(), Span { start: 2 * S, end: 3 * S + S / 2 })?;
    let output = out.path().join("styled-titles.mp4");
    render(&project, &output, &RenderControl::default())?;
    let reader = Mp4Reader::open(&output)?;
    let video = reader.video().context("Missing published video")?;
    for index in [0, 24, 25, 39, 40, 49, 50, 64, 65, 74, 75, 87, 88, 99] {
        let at = frame_tick(index, 25);
        let paused = image::DynamicImage::ImageRgba8(thumbnail(&project, at, 640, 360)?).to_rgb8();
        let (frame, _) = frame_at_time(&reader, video, at as f64 / S as f64 + 0.000001)?;
        for (label, img) in [("preview", paused), ("MP4", nv12_to_rgb(&frame, 640))] {
            let mut ink = [0; 3];
            for (_, y, pixel) in img.enumerate_pixels() {
                if pixel.0.iter().all(|&value| value > 180) {
                    ink[(y / 120).min(2) as usize] += 1;
                }
            }
            let actual = ink.map(|count| count > 20);
            assert_eq!(actual, [(25..75).contains(&index), (40..65).contains(&index), (50..88).contains(&index)],
                "{label} zones at frame {index}: {ink:?}");
            if index == 50 {
                let mut black = [0; 3];
                for (_, y, pixel) in img.enumerate_pixels() {
                    if pixel.0.iter().all(|&value| value < 20) {
                        black[(y / 120).min(2) as usize] += 1;
                    }
                }
                let space = img.get_pixel(320, 165).0;
                println!("{label}: white ink {ink:?}, black backing pixels {black:?}, navy panel margin {space:?}");
                assert!(ink[0] > 2 * ink[1], "{label} must preserve title size");
                assert!(black[0] > 500 && black[1] == 0 && black[2] > 200,
                    "{label} must preserve black title/subtitle backing and reveal the picture in the center");
                assert!(space.iter().zip([34u8, 49, 74]).all(|(actual, expected)| actual.abs_diff(expected) < 12),
                    "{label} lost the navy matte inside the unbacked title rectangle");
            }
            let [red, green, blue] = img.get_pixel(5, 5).0;
            assert!(blue > green + 12 && green > red + 8, "{label} lost its underlying picture");
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires the synthetic court and subtitle fixtures and native Windows encoders"]
fn unbacked_title_reveals_the_moving_picture_in_preview_and_export() -> Result<()> {
    use cv_core::editor::{OverlayStyle, TitleBacking, TitleSize};

    let profile = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    std::fs::create_dir_all(&profile)?;
    let out = tempfile::tempdir_in(&profile)?;
    let kit = PathBuf::from(std::env::var_os("CLIPVAULT_EDITOR_TEST_FIXTURES").context("choose the synthetic editor kit")?);
    let video_path = kit.join("inputs/Court wide.mp4");
    let srt_path = kit.join("inputs/Screening.srt");
    let original_video = std::fs::read(&video_path)?;
    let original_srt = std::fs::read(&srt_path)?;
    let mut picture = Project::default();
    picture.canvas = Canvas { width: 640, height: 384, fps: 25 };
    let id = picture.import(video_path.clone(), probe(&video_path)?)?;
    picture.append(id)?;
    picture.import_srt(&srt_path)?;

    let mut project = picture.clone();
    project.timed_text("LOOK UP.".into(), Span { start: S, end: 2 * S },
        Some(OverlayStyle { backing: TitleBacking::None, size: TitleSize::Large, ..Default::default() }))?;
    let project_path = out.path().join("unbacked.cvproj");
    project.save(&project_path)?;
    let project = Project::load(&project_path)?;
    let original_mp4 = out.path().join("baseline.mp4");
    let title_mp4 = out.path().join("unbacked.mp4");
    render(&picture, &original_mp4, &RenderControl::default())?;
    render(&project, &title_mp4, &RenderControl::default())?;
    let baseline = Mp4Reader::open(&original_mp4)?;
    let exported = Mp4Reader::open(&title_mp4)?;
    let decode = |reader: &Mp4Reader, tick| -> Result<image::RgbImage> {
        let video = reader.video().context("Missing rendered video")?;
        let (frame, _) = frame_at_time(reader, video, tick as f64 / S as f64 + 0.000001)?;
        Ok(nv12_to_rgb(&frame, 640))
    };
    let paused = |project, tick| -> Result<image::RgbImage> {
        Ok(image::DynamicImage::ImageRgba8(thumbnail(project, tick, 640, 384)?).to_rgb8())
    };
    for at in [S, 9 * S / 5] {
        for (label, original, titled) in [
            ("paused", paused(&picture, at)?, paused(&project, at)?),
            ("MP4", decode(&baseline, at)?, decode(&exported, at)?),
        ] {
            let mut ink = 0;
            let mut visible = 0;
            let mut black = 0;
            for (x, y) in (177..207).flat_map(|y| (270..370).map(move |x| (x, y))) {
                let [r, g, b] = original.get_pixel(x, y).0;
                if g < r + 35 || g < b + 35 { continue; }
                let pixel = titled.get_pixel(x, y).0;
                if pixel.iter().all(|&channel| channel > 180) {
                    ink += 1;
                }
                if pixel.iter().all(|&channel| channel < 27) {
                    black += 1;
                }
                if pixel.iter().zip([r, g, b]).all(|(actual, expected)| actual.abs_diff(expected) <= 10) {
                    visible += 1;
                }
            }
            println!("{label} at {at} ticks: {ink} white glyph, {visible} original-picture, {black} black pixels inside title");
            assert!(ink > 100 && visible > 500 && black < 10);
        }
    }
    let first = decode(&exported, S)?;
    let last = decode(&exported, 9 * S / 5)?;
    assert!((120..230).flat_map(|y| (35..210).map(move |x| (x, y)))
        .filter(|&(x, y)| first.get_pixel(x, y)[1].abs_diff(last.get_pixel(x, y)[1]) > 35).count() > 20,
        "the picture must continue moving under the title");
    let srt_output = out.path().join("screening.srt");
    project.export_srt(&srt_output)?;
    let mut restored = Project::default();
    restored.import_srt(&srt_output)?;
    assert_eq!(restored.caption_runs(), picture.caption_runs());
    assert_eq!(std::fs::read(video_path)?, original_video);
    assert_eq!(std::fs::read(srt_path)?, original_srt);
    Ok(())
}

#[test]
#[ignore = "requires a local Windows media profile and native encoders"]
fn caption_panel_and_text_exist_only_during_cue_in_preview_and_export() -> Result<()> {
    let base = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    std::fs::create_dir_all(&base)?;
    let out = tempfile::Builder::new().prefix("caption-check-").tempdir_in(&base)?;
    let mut project = Project::default();
    project.canvas = Canvas { width: 640, height: 360, fps: 25 };
    project.color([24, 150, 55], 4 * S)?;
    project.caption("Caption timing".into(), Span { start: S, end: 2 * S })?;
    project.caption("Second line".into(), Span { start: 3 * S, end: 18 * S / 5 })?;
    let movie = out.path().join("captioned.mp4");
    render(&project, &movie, &RenderControl::default())?;
    let mut published = Project::default();
    published.canvas = project.canvas;
    let id = published.import(movie.clone(), probe(&movie)?)?;
    published.append(id)?;
    let reader = Mp4Reader::open(&movie)?;
    let video = reader.video().context("Missing subtitle-test video")?;
    for (input, expected) in [(1.160, 1.160), (1.159999, 1.120), (1.160001, 1.160)] {
        let (_, actual) = frame_at_time(&reader, video, input)?;
        ensure!((actual - expected).abs() < 0.000001, "At {input}s decoded {actual}s, expected {expected}s");
    }
    let mut incorrect = Vec::new();
    for (kind, p) in [("preview", &project), ("export", &published)] {
        for (n, (time, visible)) in [(S / 2, false), (24*S/25, false), (S, true), (3*S/2, true), (49*S/25, true), (2*S, false), (51*S/25, false), (5*S/2, false), (13*S/4, true), (18*S/5, false), (15*S/4, false)].into_iter().enumerate() {
            let image = if kind == "export" {
                let (frame, _) = frame_at_time(&reader, video, time as f64 / S as f64)?;
                image::DynamicImage::ImageRgb8(nv12_to_rgb(&frame, 640)).to_rgba8()
            } else { thumbnail(p, time, 640, 360)? };
            let top_changed = (10..235).flat_map(|y| (25..615).map(move |x| (x,y)))
                .filter(|&(x,y)| image.get_pixel(x,y)[1] < 50).count();
            let mut ink = 0;
            let mut panel = 0;
            for y in 253..354 { for x in 22..618 {
                let [r,g,b,_] = image.get_pixel(x,y).0;
                if r < 45 && g < 45 && b < 45 {panel+=1;}
                if r > 178 && g > 178 && b > 178 {ink+=1;}
            }}
            println!("{kind} {time} ticks: panel {panel}, text {ink}, upper changes {top_changed}");
            if visible { image.save(base.join(format!("caption-{kind}-{n}.png")))?; }
            if top_changed >= 800 || panel > 15000 || image.get_pixel(560, 320)[1] < 50 || ((panel > 500 && ink > 60) != visible) { incorrect.push((kind, time)); }
        }
    }
    project.caption_position = CaptionPosition::Top;
    let top_mp4 = out.path().join("top.mp4");
    render(&project, &top_mp4, &RenderControl::default())?;
    let top_reader = Mp4Reader::open(&top_mp4)?;
    let (decoded, _) = frame_at_time(&top_reader, top_reader.video().context("Missing top-caption video")?, 1.501)?;
    let scrub = thumbnail(&project, 3 * S / 2, 640, 360)?;
    for image in [image::DynamicImage::ImageRgba8(scrub).to_rgb8(), nv12_to_rgb(&decoded, 640)] {
        let top_ink = (0..110).flat_map(|y| (80..560).map(move |x| (x,y)))
            .filter(|&(x,y)| image.get_pixel(x,y)[0] > 178).count();
        ensure!(top_ink > 60 && image.get_pixel(320, 325)[1] > 65, "Top placement must leave the bottom of the picture visible");
    }
    ensure!(incorrect.is_empty(), "Unexpected caption coverage: {incorrect:?}");
    Ok(())
}

#[test]
#[ignore = "requires the synthetic numbered source and native Windows encoders"]
fn scrub_before_and_during_a_credit_after_the_last_picture() -> Result<()> {
    let kit = PathBuf::from(std::env::var_os("CLIPVAULT_EDITOR_TEST_FIXTURES").context("choose the synthetic editor kit")?);
    let path = kit.join("inputs").join("Frame counter.mp4");
    let profile = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    let out = tempfile::Builder::new().prefix("end-credit-").tempdir_in(profile)?;
    for legacy in [false, true] {
        let mut project = Project::default();
        project.canvas = Canvas { width: 640, height: 360, fps: 25 };
        let mut info = probe(&path)?;
        if legacy { info.duration = 4 * S + S / 100; }
        let id = project.import(path.clone(), info)?;
        project.append(id)?;
        project.caption("End credit".into(), Span { start: 4 * S + S / 25, end: 5 * S })?;
        let movie = out.path().join(format!("credit-{legacy}.mp4"));
        render(&project, &movie, &RenderControl::default())?;
        let reader = Mp4Reader::open(&movie)?;
        let video = reader.video().context("Missing credit video")?;
        for (at, expected_text) in [(4 * S, false), (4 * S + S / 25, true), (4 * S + S / 2, true)] {
            let scrub = thumbnail(&project, at, 640, 360)?;
            let (decoded, _) = frame_at_time(&reader, video, at as f64 / S as f64)?;
            let exported = nv12_to_rgb(&decoded, 640);
            for image in [image::DynamicImage::ImageRgba8(scrub).to_rgb8(), exported] {
                let ink = image.pixels().filter(|p| p[0] > 130 && p[1] > 130 && p[2] > 130).count();
                ensure!((ink > 40) == expected_text, "legacy {legacy}, {at} ticks: {ink} bright pixels");
                ensure!(image.get_pixel(16, 16)[1] < 20, "expected black after the last picture");
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires the synthetic numbered source and native Windows encoders"]
fn a_single_frame_credit_switches_on_the_requested_presentation_frame() -> Result<()> {
    let kit = PathBuf::from(std::env::var_os("CLIPVAULT_EDITOR_TEST_FIXTURES").context("choose the synthetic editor kit")?);
    let path = kit.join("inputs").join("Frame counter.mp4");
    let base = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    let temp = tempfile::Builder::new().prefix("cue-splice-").tempdir_in(&base)?;
    let mut failures = Vec::new();
    for fps in [24, 30, 60] {
        let mut project = Project::default();
        project.canvas = Canvas { width: 640, height: 360, fps };
        project.caption_position = CaptionPosition::Top;
        let asset = project.import(path.clone(), probe(&path)?)?;
        project.append(asset)?;
        let splice = 55 * S / 10;
        let end = splice + 15 * S / 1000;
        project.caption("I".into(), Span { start: 4 * S, end: splice })?;
        project.caption("WIDE OPEN SCREENING CREDIT".into(), Span { start: splice, end })?;
        project.caption("I".into(), Span { start: end, end: 6 * S })?;
        let movie = temp.path().join(format!("credit-{fps}.mp4"));
        render(&project, &movie, &RenderControl::default())?;
        let reader = Mp4Reader::open(&movie)?;
        let video = reader.video().context("No exported video")?;
        let half_frame = S / (2 * u64::from(fps));
        for (sample_time, expected_wide) in [(splice - half_frame, false), (splice, true), (splice + 3 * half_frame, false)] {
            let (frame, pts) = frame_at_time(&reader, video, sample_time as f64 / S as f64)?;
            let image = nv12_to_rgb(&frame, 640);
            let xs = (12..110).flat_map(|y| (0..640).filter(|&x| image.get_pixel(x, y)[0] > 150).collect::<Vec<_>>());
            let bounds = xs.fold(None::<(u32, u32)>, |bounds, x| Some(bounds.map_or((x,x), |(l,r)| (l.min(x), r.max(x)))));
            let width = bounds.map_or(0, |(left,right)| right-left+1);
            if width == 0 || (width > 90) != expected_wide { failures.push((fps, sample_time, pts, width, expected_wide)); }
        }
    }
    ensure!(failures.is_empty(), "Caption changes landed on the wrong published frame: {failures:?}");
    Ok(())
}

#[test]
#[ignore = "uses native Windows composition and a disposable Editor media profile"]
fn off_grid_still_cut_matches_preview_at_caption_start_and_exclusive_end() -> Result<()> {
    use cv_core::editor::{frame_tick, last_frame};

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.clipvault-local/edge-dev").canonicalize()?;
    let profile = cv_core::paths::data_dir().canonicalize()?;
    ensure!(profile.starts_with(&root), "Use a disposable Editor test profile");
    let work = tempfile::tempdir_in(profile)?;
    for (fps, cut_ms, begins) in [(24, 5510, true), (25, 5490, true), (30, 5510, true), (30, 5510, false), (60, 5505, true)] {
        let mut project = Project::default();
        project.canvas = Canvas { width: 640, height: 360, fps };
        let cut = cut_ms * S / 1000;
        let end = 6 * S;
        project.color([16, 175, 32], cut)?;
        project.color([170, 16, 32], end - cut)?;
        let cue = if begins { Span { start: cut, end } } else { Span { start: 5 * S, end: cut } };
        project.caption("Caption at a fractional cut".into(), cue)?;
        let output = work.path().join(format!("{fps}-{begins}.mp4"));
        render(&project, &output, &RenderControl::default())?;
        let reader = Mp4Reader::open(&output)?;
        let video = reader.video().context("Missing published video")?;
        let previous = last_frame(cut, fps).context("The cut has no outgoing frame")?;
        for index in [previous, previous + 1, previous + 2] {
            let at = frame_tick(index, fps);
            let input_seconds = at as f64 / S as f64;
            let (frame, presented) = frame_at_time(&reader, video, input_seconds + 0.000001)?;
            assert!((presented - input_seconds).abs() < 0.000001);
            let paused = image::DynamicImage::ImageRgba8(thumbnail(&project, at, 640, 360)?).to_rgb8();
            let published = nv12_to_rgb(&frame, 640);
            for (path, pixels) in [("paused", paused), ("published", published)] {
                let [r, g, _] = pixels.get_pixel(32, 4).0;
                let caption_ink = pixels.pixels().filter(|pixel| pixel.0[..3].iter().all(|&channel| channel > 180)).count();
                assert_eq!(r > g, at >= cut, "{path} picture at {at} ticks and {fps} fps");
                assert_eq!(caption_ink > 100, cue.start <= at && at < cue.end,
                    "{path} caption at {at} ticks and {fps} fps: {caption_ink} bright pixels");
            }
        }
    }
    Ok(())
}


#[test]
#[ignore = "requires a Windows media profile and native encoders"]
fn inset_and_two_independent_title_overlays_match_paused_proxy_and_mp4() -> Result<()> {
    use cv_core::editor::{frame_tick, OverlayStyle, TitleBacking, TitlePosition, TitleSize};

    let base = PathBuf::from(std::env::var_os("CLIPVAULT_DATA_DIR").context("choose a test profile")?);
    let out = tempfile::tempdir_in(base)?;
    let mut project = Project::default();
    project.canvas = Canvas { width: 640, height: 360, fps: 25 };
    project.caption_inset_percent = 13;
    project.color([24, 142, 53], 4 * S)?;
    let top = OverlayStyle { position: TitlePosition::Top, size: TitleSize::Small, scale_percent: 130, extra_padding_percent: 3, ..Default::default() };
    let center = OverlayStyle { size: TitleSize::Small, scale_percent: 85, backing: TitleBacking::None, ..Default::default() };
    project.timed_text("Première projection\nMeet at the café".into(), Span { start: S, end: 3 * S }, Some(top))?;
    project.timed_text("Salle ouverte".into(), Span { start: 30 * S / 25, end: 60 * S / 25 }, Some(center))?;
    project.caption("Bienvenue au café.".into(), Span { start: S, end: 45 * S / 25 })?;
    let editable = out.path().join("dual.cvproj");
    project.save(&editable)?;
    let project = Project::load(&editable)?;
    let published = out.path().join("published.mp4");
    render(&project, &published, &RenderControl::default())?;
    let proxy = out.path().join("proxy.mp4");
    let proxy_start = frame_tick(12, 25);
    render(&project.slice(Span { start: proxy_start, end: 4 * S })?, &proxy, &RenderControl::default())?;
    let readers = [(Mp4Reader::open(&published)?, 0), (Mp4Reader::open(&proxy)?, proxy_start)];
    let decode = |reader: &Mp4Reader, tick| -> Result<image::RgbImage> {
        let video = reader.video().context("Missing subtitle and title test video")?;
        let (img, _) = frame_at_time(reader, video, tick as f64 / S as f64 + 0.000001)?;
        Ok(nv12_to_rgb(&img, 640))
    };
    let footprint = |img: &image::RgbImage, bounds: std::ops::Range<u32>| -> (u32, u32) {
        let mut first = bounds.end;
        let mut last = bounds.start;
        for y in bounds {
            if (60..580).filter(|&x| img.get_pixel(x, y).0.iter().all(|&channel| channel > 180)).count() > 1 {
                first = first.min(y);
                last = last.max(y + 1);
            }
        }
        if first < last { (first, last) } else { (0, 0) }
    };
    let bands = |image: &image::RgbImage| [0..120, 120..235, 235..360].map(|zone| footprint(image, zone));
    for index in [24, 25, 29, 30, 44, 45, 59, 60, 74, 75] {
        let at = frame_tick(index, 25);
        let still = image::DynamicImage::ImageRgba8(thumbnail(&project, at, 640, 360)?).to_rgb8();
        let still = bands(&still);
        let expected = [(25..75).contains(&index), (30..60).contains(&index), (25..45).contains(&index)];
        assert_eq!(still.map(|(first, last)| first < last), expected, "preview frame {index}");
        for (reader, offset) in &readers {
            let actual = bands(&decode(reader, at - offset)?);
            assert_eq!(actual.map(|(first, last)| first < last), expected, "native frame {index}");
            for ((first, last), (real_first, real_last)) in still.into_iter().zip(actual) {
                assert!(first.abs_diff(real_first) < 4 && last.abs_diff(real_last) < 4, "frame {index}: {still:?} vs {actual:?}");
            }
        }
    }
    Ok(())
}
