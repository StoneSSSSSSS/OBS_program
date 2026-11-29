use super::*;
use cv_core::editor::Rotation;

#[test]
fn paused_cache_limits_retention_and_rejects_in_flight_frames_after_reset() -> Result<()> {
    let ctx = egui::Context::default();
    let mut project = Project::default();
    project.color([0; 3], TICKS_PER_SECOND)?;
    let mut availability = Availability::default();
    let mut preview = Preview::default();
    let mut first = None;

    for tick in 0..=THUMBNAIL_CACHE_SIZE as u64 {
        let pixels = Arc::new(egui::ColorImage::filled(
            [THUMBNAIL_EDGE; 2], Color32::from_gray(tick as u8),
        ));
        if tick == 0 { first = Some(Arc::downgrade(&pixels)); }
        let image = Arc::new(ThumbnailImage { pixels, sources: Some(Vec::new()) });
        let (tx, result) = mpsc::channel();
        tx.send(Ok(image))?;
        preview.thumbnail = Some(ThumbnailTask { key: (1, tick), result, obsolete: false });
        let mut playhead = tick;
        preview.poll(&ctx, &project, 1, &mut playhead, &mut availability);
        assert_eq!(preview.displayed, Some((1, preview_time(&project, tick))));
        ctx.tex_manager().write().take_delta().clear();
    }
    assert!(first.unwrap().upgrade().is_none());
    assert_eq!(preview.thumbnail_cache.len(), THUMBNAIL_CACHE_SIZE);
    let bytes: usize = preview.thumbnail_cache.iter().map(|(_, image)| {
        image.pixels.pixels.len() * std::mem::size_of::<Color32>()
    }).sum();
    assert_eq!(bytes, 6_553_600);

    let (tx, result) = mpsc::channel();
    preview.thumbnail = Some(ThumbnailTask { key: (1, 0), result, obsolete: false });
    let late = Arc::clone(&preview.thumbnail_cache.back().unwrap().1);
    preview.reset();
    preview.next_thumb = Some(Instant::now() + Duration::from_secs(1));
    tx.send(Ok(late))?;
    preview.poll(&ctx, &project, 1, &mut 0, &mut availability);
    assert!(preview.thumbnail.is_none());
    assert!(preview.thumbnail_cache.is_empty());
    assert!(preview.displayed.is_none());
    assert!(preview.shown.is_none());
    Ok(())
}

fn await_thumbnail(
    preview: &mut Preview, ctx: &egui::Context, project: &Project, revision: u64,
    mut at: u64, availability: &mut Availability,
) -> Result<(Duration, Arc<egui::ColorImage>)> {
    let start = Instant::now();
    while preview.shown != Some((revision, at)) {
        preview.poll(ctx, project, revision, &mut at, availability);
        if preview.shown == Some((revision, at)) { break; }
        anyhow::ensure!(start.elapsed() < Duration::from_secs(15), "Thumbnail timed out");
        std::thread::sleep(Duration::from_micros(250));
    }
    let elapsed = start.elapsed();
    anyhow::ensure!(preview.error.is_none(), "{:?}", preview.error);
    assert_eq!(preview.displayed, Some((revision, preview_time(project, at))));
    let texture = preview.texture.as_ref().context("Preview texture missing")?.id();
    let mut deltas = ctx.tex_manager().write().take_delta();
    let upload = deltas.set.remove(&texture).and_then(|mut updates| updates.pop());
    deltas.clear();
    let egui::ImageData::Color(pixels) = upload.context("Preview did not upload the requested frame")?.image;
    Ok((elapsed, pixels))
}

#[test]
fn paused_project_end_holds_the_actual_last_caption_frame() -> Result<()> {
    let end = 15 * TICKS_PER_SECOND / 2;
    for (fps, index) in [(24, 179), (25, 187), (30, 224), (60, 449)] {
        let mut project = Project::default();
        project.canvas.fps = fps;
        let last = frame_tick(index, fps);
        project.caption("Final frame".into(), Span { start: last, end })?;
        let previous = frame_tick(index - 1, fps);
        let before = render_thumbnail(&project, previous)?;
        let final_picture = render_thumbnail(&project, last)?;
        let ending = render_thumbnail(&project, end)?;
        assert_ne!(before.pixels, final_picture.pixels, "{fps} fps");
        assert_eq!(ending.pixels, final_picture.pixels, "{fps} fps");
    }
    Ok(())
}

#[test]
#[ignore = "Uses the project-local two-angle Windows editor fixture"]
fn native_repeated_steps_keep_exact_pixels_and_invalidate_on_edit_and_missing_media() -> Result<()> {
    const LEFT: u64 = 17_600_000;
    const RIGHT: u64 = 18_000_000;
    const AFTER: u64 = 18_400_000;
    const STEPS: [u64; 8] = [LEFT, RIGHT, AFTER, RIGHT, LEFT, RIGHT, AFTER, RIGHT];

    let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.clipvault-local").canonicalize()?;
    let fixture = local.join("qa/editor-reviews/sports-delivery-two-339d4bfe/output/Center Court Replay.cvproj");
    let work = cv_core::paths::data_dir().canonicalize()?;
    anyhow::ensure!(work.starts_with(&local), "Use an isolated CLIPVAULT_DATA_DIR under .clipvault-local");
    let copies = tempfile::tempdir_in(work)?;
    let mut project = Project::load(&fixture)?;
    for asset in &mut project.assets {
        let copy = copies.path().join(asset.path.file_name().context("Fixture filename missing")?);
        fs::copy(&asset.path, &copy)?;
        asset.path = copy;
    }

    let ctx = egui::Context::default();
    let mut availability = Availability::default();
    availability.sync(&project.assets);
    let mut preview = Preview::default();
    let (cold, _) = await_thumbnail(&mut preview, &ctx, &project, 1, 0, &mut availability)?;
    let mut uncached = Vec::new();
    let mut expected = Vec::new();
    for at in STEPS {
        preview.thumbnail_cache.clear();
        preview.seek(&ctx, &project, 1, at);
        let (elapsed, pixels) = await_thumbnail(&mut preview, &ctx, &project, 1, at, &mut availability)?;
        uncached.push(elapsed);
        expected.push(pixels);
    }
    assert_ne!(expected[0].pixels, expected[1].pixels);
    assert_ne!(expected[1].pixels, expected[2].pixels);

    let mut warmed = Vec::new();
    for at in [LEFT, RIGHT, AFTER] {
        preview.seek(&ctx, &project, 1, at);
        let (_, pixels) = await_thumbnail(&mut preview, &ctx, &project, 1, at, &mut availability)?;
        warmed.push((at, pixels));
    }
    let mut repeated = Vec::new();
    for (at, expected) in STEPS.into_iter().zip(expected) {
        preview.seek(&ctx, &project, 1, at);
        let (elapsed, pixels) = await_thumbnail(&mut preview, &ctx, &project, 1, at, &mut availability)?;
        assert_eq!(*pixels, *expected);
        assert!(Arc::ptr_eq(&pixels, &warmed.iter().find(|(tick, _)| *tick == at).unwrap().1));
        repeated.push(elapsed);
    }
    uncached.sort_unstable();
    repeated.sort_unstable();
    eprintln!("cold {cold:?}, uncached steps median {:?} max {:?}, repeated steps median {:?} max {:?}",
        uncached[4], uncached[7], repeated[4], repeated[7]);

    project.shots[0].visual_transform.rotation = Rotation::Clockwise90;
    preview.invalidate(&ctx);
    assert!(preview.thumbnail_cache.is_empty());
    let (_, changed) = await_thumbnail(&mut preview, &ctx, &project, 2, LEFT, &mut availability)?;
    let newly_rendered = render_thumbnail(&project, LEFT)?;
    assert_eq!(*changed, *newly_rendered.pixels);
    assert_ne!(*changed, *warmed[0].1);

    preview.seek(&ctx, &project, 2, RIGHT);
    await_thumbnail(&mut preview, &ctx, &project, 2, RIGHT, &mut availability)?;
    let missing_asset = &project.assets[0];
    let moved = copies.path().join("Moved court wide.mp4");
    fs::rename(&missing_asset.path, &moved)?;
    assert!(preview.thumbnail_cache.iter().any(|(key, _)| *key == (2, LEFT)));
    preview.seek(&ctx, &project, 2, LEFT);
    let error = await_thumbnail(&mut preview, &ctx, &project, 2, LEFT, &mut availability).unwrap_err();
    assert!(error.to_string().contains("Media offline"), "{error}");
    assert!(availability.missing(missing_asset.id));
    assert_eq!(preview.displayed, Some((2, RIGHT)));
    assert!(preview.thumbnail_cache.iter().all(|(key, _)| *key != (2, LEFT)));

    project.relink(missing_asset.id, moved, missing_asset.info)?;
    availability.sync(&project.assets);
    preview.invalidate(&ctx);
    let (_, recovered) = await_thumbnail(&mut preview, &ctx, &project, 3, LEFT, &mut availability)?;
    assert_eq!(*recovered, *changed);
    assert!(!Arc::ptr_eq(&recovered, &changed));
    Ok(())
}

#[test]
fn opening_and_successor_segments_cover_the_timeline_without_overlap() {
    let s = TICKS_PER_SECOND;
    let total = 26 * s;
    let mut segment = opening_span(total, 0, 25);
    assert_eq!(segment, Span { start: 0, end: 4 * s });
    for end in [12 * s, 24 * s, total] {
        let previous_end = segment.end;
        segment = successor_span(total, previous_end, 25).unwrap();
        assert_eq!(segment, Span { start: previous_end, end });
    }
    assert!(successor_span(total, total, 25).is_none());

    let segment = opening_span(total, 7 * s + s / 2, 30);
    assert_eq!(segment, Span { start: 7 * s, end: 11 * s });
    assert_eq!(successor_span(total, segment.end, 30), Some(Span { start: 11 * s, end: 23 * s }));
    assert_eq!(opening_span(12 * s + s / 100, 10 * s, 30), Span { start: 0, end: 12 * s + s / 100 });
    assert_eq!(successor_span(24 * s + s / 100, 12 * s, 30), Some(Span { start: 12 * s, end: 24 * s + s / 100 }));
}

#[test]
fn edit_and_pause_keep_a_cancelled_render_in_its_slot_and_remove_late_output() -> Result<()> {
    let ctx = egui::Context::default();
    let mut project = Project::default();
    let total = 26 * TICKS_PER_SECOND;
    project.color([64; 3], total)?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stale.mp4");
    let (resume, release) = mpsc::channel();
    let obsolete = Arc::new(EditorSegment { span: opening_span(total, 0, 30), render_start: 0, project_end: total, path: path.clone() });
    let mut preview = Preview::default();
    let worker = Worker::spawn(&ctx, "test-render-slot", move |_control| {
        release.recv()?;
        fs::write(&obsolete.path, b"late output")?;
        Ok(obsolete)
    })?;
    let original = Arc::clone(&worker.control);
    preview.task = Some(ProxyTask { revision: 1, cancelled: false, worker });

    preview.invalidate(&ctx);
    preview.start(&ctx, &project, 2, 13 * TICKS_PER_SECOND);
    assert!(preview.task.as_ref().unwrap().cancelled);
    assert!(Arc::ptr_eq(&preview.task.as_ref().unwrap().worker.control, &original));

    preview.pause();
    resume.send(())?;
    let mut availability = Availability::default();
    let deadline = Instant::now() + Duration::from_secs(4);
    while preview.task.is_some() {
        let mut at = 13 * TICKS_PER_SECOND;
        preview.poll(&ctx, &project, 2, &mut at, &mut availability);
        anyhow::ensure!(Instant::now() < deadline, "late render did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(preview.proxy.is_none());
    assert!(preview.next_proxy.is_none());
    assert!(!path.exists(), "an obsolete preview file was left behind");
    Ok(())
}

#[test]
fn render_handles_cover_both_sides_of_a_join_on_the_picture_grid() {
    let total = 26 * TICKS_PER_SECOND;
    for fps in [24, 25, 30, 50, 60] {
        let left = opening_span(total, 0, fps);
        let right = successor_span(total, left.end, fps).unwrap();
        let rendered_left = render_span(left, total, fps);
        let rendered_right = render_span(right, total, fps);
        assert_eq!(rendered_left.start, 0);
        assert!(rendered_left.end - left.end >= TICKS_PER_SECOND / 7);
        assert!(right.start - rendered_right.start >= TICKS_PER_SECOND / 7);
        assert_eq!(frame_tick(frame_number(rendered_right.start, fps), fps), rendered_right.start);
        let tail = Span { start: 24 * TICKS_PER_SECOND, end: total };
        assert_eq!(render_span(tail, total, fps).end, total);
    }
}

#[test]
fn final_seek_in_a_short_program_uses_one_bounded_proxy() {
    let s = TICKS_PER_SECOND;
    for fps in [24, 25, 30, 50, 60] {
        for total in [7 * s, 9 * s, 12 * s + 1] {
            for at in [0, 2 * s, 42 * s / 10] {
                assert_eq!(opening_span(total, at, fps), Span { start: 0, end: total });
            }
        }
        let newsroom = opening_span(7 * s, 68 * s / 10, fps);
        assert_eq!(newsroom, Span { start: 6 * s, end: 7 * s });
        assert!(successor_span(7 * s, newsroom.end, fps).is_none());
        let portrait = opening_span(9 * s, 86 * s / 10, fps);
        assert_eq!(portrait, Span { start: 8 * s, end: 9 * s });
        assert!(successor_span(9 * s, portrait.end, fps).is_none());
        assert_eq!(opening_span(9 * s + 1, 9 * s, fps), Span { start: 8 * s, end: 9 * s + 1 });
        assert_eq!(opening_span(5 * s, 3 * s, fps), Span { start: 0, end: 5 * s });
    }
}

#[test]
#[ignore = "uses the private synthetic sports-vertical review and its decoded export"]
fn native_midshot_playback_proxy_preserves_the_exported_pictures() -> Result<()> {
    use cv_media::{mf::h264dec::nv12_to_rgb, mp4::reader::Mp4Reader, thumb::frame_at_time};

    let fixture = std::env::var_os("CLIPVAULT_EDITOR_REVIEW_FIXTURES")
        .context("Set CLIPVAULT_EDITOR_REVIEW_FIXTURES to the sports-vertical review folder")?;
    let output = PathBuf::from(fixture).join("output");
    let mut project = Project::load(&output.join("Finals Vertical.cvproj"))?;
    let fps = project.canvas.fps;
    assert_eq!(fps, 24);
    assert_eq!(project.duration(), 9 * TICKS_PER_SECOND);

    let read_counter = |reader: &Mp4Reader, frame: u64| -> Result<Option<u32>> {
        let track = reader.video().context("Missing video track")?;
        let (decoded, _) = frame_at_time(reader, track, (frame as f64 + 0.25) / f64::from(fps))?;
        let frame = image::imageops::resize(&nv12_to_rgb(&decoded, 0), 108, 192, image::imageops::FilterType::Triangle);
        let [r, g, _] = frame.get_pixel(54, 96).0;
        if g <= r { return Ok(None); }
        const SEGMENTS: [(u32, u32); 7] = [(2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4)];
        const DIGITS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
        let mut number = 0;
        for digit in 0..3 {
            let mut mask = 0;
            for (bit, (x, y)) in SEGMENTS.into_iter().enumerate() {
                let pixel = frame.get_pixel(43 + (digit * 7 + x) * 2, 8 + y * 2);
                if pixel.0.iter().map(|&v| u16::from(v)).sum::<u16>() > 405 {
                    mask |= 1 << bit;
                }
            }
            number = number * 10 + DIGITS.iter().position(|&digit| digit == mask)
                .context("Unexpected court counter digits")? as u32;
        }
        Ok(Some(number))
    };

    let exported = Mp4Reader::open(&output.join("Finals Vertical.mp4"))?;
    for (tail, expected_base) in [(0, 0), (9 * TICKS_PER_SECOND, 102)] {
        if tail != 0 { project.color([0; 3], tail)?; }
        let ctx = egui::Context::default();
        let mut preview = Preview::default();
        preview.start(&ctx, &project, 1, frame_tick(131, fps));
        let task = preview.task.take().context("Play did not schedule a native preview")?;
        let start = Instant::now();
        let segment = loop {
            if let Some(proxy) = task.worker.result() { break proxy?; }
            anyhow::ensure!(start.elapsed() < Duration::from_secs(30), "Playback proxy did not finish");
            std::thread::sleep(Duration::from_millis(15));
        };
        let base = frame_number(segment.render_start, fps);
        assert_eq!(base, expected_base, "unexpected playback render start");
        assert!(segment.span.start - segment.render_start <= 2 * TICKS_PER_SECOND);
        let proxy = Mp4Reader::open(&segment.path)?;
        for (frame, expected) in [(129, Some(103)), (130, Some(104)), (131, Some(105)), (132, None), (133, None)] {
            let published = read_counter(&exported, frame)?;
            let played = read_counter(&proxy, frame - base)?;
            eprintln!("Playback start #{}, frame #{}: proxy {played:?}, export {published:?}", base + 1, frame + 1);
            assert_eq!(published, expected);
            assert_eq!(played, published, "preview at project frame #{}", frame + 1);
        }
    }
    Ok(())
}

#[test]
fn compact_seeking_overlay_identifies_the_held_and_requested_frames() -> Result<()> {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let mut project = Project::default();
    project.canvas.fps = 24;
    project.color([12; 3], 9 * TICKS_PER_SECOND)?;
    let shown = frame_tick(29, 24);
    let requested = frame_tick(30, 24);
    let preview = Preview { displayed: Some((1, shown)), shown: Some((1, shown)), ..Preview::default() };
    let rect = Rect::from_min_size(egui::pos2(12.0, 12.0), egui::vec2(138.0, 245.0));
    let input = egui::RawInput { screen_rect: Some(rect.expand(12.0)), ..Default::default() };
    let mut result = ctx.run_ui(input, |ui| {
        preview.picture(ui, rect, &project, Color32::WHITE, 1, requested);
    });
    result.textures_delta.clear();
    let label = result.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text() == "Showing frame 30\nSeeking frame 31…" => Some(text),
        _ => None,
    }).expect("both picture numbers");
    assert_eq!(label.galley.rows.len(), 2);
    assert!(rect.contains_rect(label.visual_bounding_rect()));
    Ok(())
}

#[test]
fn cancelled_export_keeps_its_destination_and_late_cancel_preserves_results() -> Result<()> {
    let destination = PathBuf::from("chosen.mp4");
    for (result, expected) in [
        (Err(editor::RenderCancelled.into()), "cancelled"),
        (Ok(()), "saved"),
        (Err(anyhow::anyhow!("Encoder failed")), "failed"),
    ] {
        let (sender, receiver) = mpsc::channel();
        let worker = Worker { control: Arc::new(RenderControl::default()), result: receiver };
        let mut export = Export { task: Some((destination.clone(), worker)), completed: None };
        // The UI can still show Cancel Export after the worker has produced its outcome.
        assert!(matches!(export.status(), Some(ExportStatus::Running(_, _))));
        sender.send(result)?;
        export.cancel();
        export.poll();
        assert!(export.idle());
        match (expected, export.status()) {
            ("cancelled", Some(ExportStatus::Cancelled(path)))
            | ("saved", Some(ExportStatus::Saved(path))) => assert_eq!(path, destination),
            ("failed", Some(ExportStatus::Failed(message))) => assert_eq!(message, "Export: Encoder failed"),
            _ => panic!("Export did not retain the {expected} result"),
        }
    }
    Ok(())
}

#[test]
#[ignore = "uses private long synthetic fractional playback fixtures"]
fn observe_sustained_long_fractional_playback() -> Result<()> {
    use cv_core::editor::{Canvas, Framing};

    let root = std::env::var_os("CLIPVAULT_LONG_FRACTIONAL_FIXTURES")
        .context("Missing isolated fractional evidence fixture")?;
    let root = PathBuf::from(root);
    let run_length = 10 * TICKS_PER_SECOND;
    for (label, input, fps, start, first, after) in [
        ("2997-24", "Court wide 2997 130s.mp4", 24, 1455, 30, 3012),
        ("23976-30", "Court wide 23976 130s.mp4", 30, 1794, 36, 3570),
    ] {
        let mut project = Project::default();
        project.canvas = Canvas { width: 180, height: 320, fps };
        let shot_start = frame_tick(first, fps);
        let shot_end = frame_tick(after, fps);
        project.color([180, 15, 160], shot_start)?;
        let input = root.join("fixture/inputs").join(input);
        let id = project.import(input.clone(), editor::probe(&input)?)?;
        project.append(id)?;
        let seek = TICKS_PER_SECOND / 5;
        project.shots[1].range = Span { start: seek, end: seek + shot_end - shot_start };
        project.shots[1].gain = 0.0;
        project.shots[1].visual_transform.framing = Framing::Fill { horizontal: 100, vertical: 50 };
        project.color([105, 60, 210], 2 * TICKS_PER_SECOND)?;
        let ctx = egui::Context::default();
        let mut preview = Preview::default();
        let mut availability = Availability::default();
        availability.sync(&project.assets);
        let mut at = frame_tick(start, fps);
        preview.seek(&ctx, &project, 1, at);
        await_thumbnail(&mut preview, &ctx, &project, 1, at, &mut availability)?;
        let held = preview.texture.as_ref().context("Paused preview is missing")?.id();
        let end = at + run_length;
        let launched = Instant::now();
        let mut displayed: Option<u64> = None;
        let mut segment: Option<u64> = None;
        let mut n = 0;
        let mut checked = 0;
        preview.start(&ctx, &project, 1, at);
        assert!(preview.preparing(at));
        assert_eq!(preview.texture.as_ref().unwrap().id(), held);
        assert_eq!(preview.displayed, Some((1, at)));
        loop {
            preview.poll(&ctx, &project, 1, &mut at, &mut availability);
            ctx.tex_manager().write().take_delta().clear();
            anyhow::ensure!(preview.error.is_none(), "Playback error {:?}", preview.error);
            anyhow::ensure!(launched.elapsed() < Duration::from_secs(45), "Playback stalled in {label}");
            if let Some(proxy) = preview.proxy.as_ref() {
                if segment != Some(proxy.span.start) {
                    segment = Some(proxy.span.start);
                    eprintln!("SUST-SEGMENT {label} {} {} {} {:?}",
                        proxy.span.start, proxy.span.end, proxy.render_start, launched.elapsed());
                }
            }
            if let Some(image) = preview.player.as_ref().and_then(|player| player.frame()) {
                let stamp = ticks(image.at_seconds);
                let frame = frame_number(stamp, fps);
                if displayed != Some(frame) && frame >= start && stamp <= end {
                    if displayed.is_none() {
                        eprintln!("SUST-START {label} {} {:?}", frame + 1, launched.elapsed());
                    }
                    let pixels = image::RgbaImage::from_raw(image.width as u32, image.height as u32, image.rgba.clone())
                        .context("Incomplete native frame")?;
                    let pixels = image::imageops::resize(&pixels, 108, 192, image::imageops::FilterType::Triangle);
                    let mut digits = String::new();
                    const MARKS: [(u32, u32); 7] = [(2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4)];
                    const MASKS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
                    for digit in 0..3 {
                        let mut mask = 0;
                        for (bit, (x, y)) in MARKS.into_iter().enumerate() {
                            let p = pixels.get_pixel(43 + (digit * 7 + x) * 2, 8 + y * 2);
                            if p.0[..3].iter().map(|&v| u16::from(v)).sum::<u16>() > 405 {
                                mask |= 1 << bit;
                            }
                        }
                        digits.push(MASKS.iter().position(|&v| v == mask)
                            .map_or('?', |position| char::from(b'0' + position as u8)));
                    }
                    let expected = match (label, frame + 1) {
                        ("2997-24", 1456) => Some("286"),
                        ("2997-24", 1459) => Some("289"),
                        ("2997-24", 1540) => Some("091"),
                        ("2997-24", 1633) => Some("207"),
                        ("2997-24", 1634) => Some("208"),
                        ("23976-30", 1795) => Some("210"),
                        ("23976-30", 1797) => Some("211"),
                        ("23976-30", 1802) => Some("216"),
                        ("23976-30", 2011) => Some("083"),
                        ("23976-30", 2013) => Some("084"),
                        _ => None,
                    };
                    if let Some(expected) = expected {
                        assert_eq!(digits, expected, "Playback preview at project frame #{}", frame + 1);
                        checked += 1;
                    }
                    n += 1;
                    eprintln!("SUST-FRAME {label} {} {digits}", frame + 1);
                    displayed = Some(frame);
                }
                if stamp >= end { break; }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        eprintln!("SUST-DONE {label} {n} {:?}", launched.elapsed());
        assert!(n > fps * 8, "Not enough output frames observed");
        assert!(checked >= 4, "Not enough independently decoded frame checks observed");
        if let Some(task) = preview.task.take() {
            task.worker.control.cancel();
            let cancelling = Instant::now();
            while task.worker.result().is_none() {
                anyhow::ensure!(cancelling.elapsed() < Duration::from_secs(15), "Preview render did not cancel");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let owned_paths: Vec<_> = preview.proxy.iter().chain(preview.next_proxy.iter())
            .map(|segment| segment.path.clone()).collect();
        preview.reset();
        let closing = Instant::now();
        while owned_paths.iter().any(|path| path.exists()) {
            anyhow::ensure!(closing.elapsed() < Duration::from_secs(5), "Preview retained an owned proxy");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}
