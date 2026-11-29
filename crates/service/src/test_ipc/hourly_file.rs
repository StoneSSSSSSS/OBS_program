//! One real hour of native archive capture, followed by an IPC cut across the file boundary.

use super::*;
use cv_media::mp4::reader::Mp4Reader;
use cv_media::probe::{probe_reader, TrackRole};

const HOUR_MS: i64 = 3_600_000;
const TAIL_MS: i64 = 4_000;
const SIDE_MS: i64 = 2_000;
const FPS: u32 = 20;
const MAX_BYTES: u64 = 600 * 1024 * 1024;
const VIDEO_SCALE: u64 = 90_000;
const AAC_SCALE: u64 = 48_000;
const AAC_FRAME: u64 = 1024;

#[test]
#[ignore = "Records an owned synthetic HWND for an actual hour using the default archive rotation"]
fn owned_window_default_hourly_archive() -> Result<()> {
    ensure!(
        std::env::var("CLIPVAULT_QA_CAPTURE_WINDOW").as_deref() == Ok("1"),
        "Set CLIPVAULT_QA_CAPTURE_WINDOW=1 for this isolated native test"
    );
    let root = std::env::current_dir()?.canonicalize()?;
    ensure!(root.join(".clipvault-project").is_file(), "Run from the Stone project root");
    let qa = root.join(".clipvault-local/qa").canonicalize()?;
    let dir = cv_core::paths::data_dir();
    ensure!(
        qa.starts_with(&root) && dir.parent().context("Missing QA profile parent")?.canonicalize()?.starts_with(&qa),
        "Use a new clipvault-ipc-* profile under .clipvault-local/qa"
    );
    let fixture = PathBuf::from(
        std::env::var_os("CLIPVAULT_TEST_FIXTURE").context("Missing project-local synthetic seed")?,
    );
    let fixture = fixture.canonicalize()?;
    ensure!(
        fixture.starts_with(&qa) && fixture == qa.join("fixtures/synthetic-40s.mp4").canonicalize()?,
        "Use the existing project QA synthetic-40s.mp4 seed"
    );

    // This declaration order stops the recorder before destroying the HWND on error.
    let window;
    let mut profile = TestProfile::with_wave_worker(true, waves::run)?;
    let db = Db::open_default()?;
    std::fs::remove_file(&profile.recording.path)?;
    profile.client.call(Request::RescanLibrary, REQUEST_TIMEOUT)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    while !db.list_recordings()?.is_empty() {
        ensure!(Instant::now() < deadline, "The isolated synthetic seed is still indexed");
        thread::sleep(Duration::from_millis(50));
    }

    let mut cfg = profile.shared.cfg();
    cfg.recording.enabled = true;
    cfg.recording.history_mode = HistoryMode::Archive;
    ensure!(
        cfg.recording.archive_segment_seconds() == 3600,
        "Production archive default is no longer one hour"
    );
    cfg.recording.fps = FPS;
    cfg.recording.keyframe_interval_secs = 1;
    cfg.recording.max_height = 360;
    cfg.recording.encoder = "software".into();
    cfg.recording.quality = "custom".into();
    cfg.recording.bitrate_kbps = 500;
    cfg.recording.audio_bitrate_kbps = 64;
    cfg.recording.app_tracks = false;
    cfg.recording.show_cursor = false;
    cfg.audio.record_mic = false;
    cfg.audio.mic_guard = false;
    let folder = PathBuf::from(&cfg.recording.folder);
    cfg.save()?;
    *profile.shared.cfg.write() = cfg;

    window = SyntheticWindow::open()?;
    let hwnd = window.hwnd;
    let rx = profile.engine_rx.take().context("Owned-window engine channel")?;
    let shared = profile.shared.clone();
    let armed = Instant::now();
    println!("Capturing synthetic HWND {hwnd:#x}, with silent audio, in {}", dir.display());
    profile.engine = Some(spawn("hourly-window-engine", move || {
        engine::run_test_archive_window(shared, rx, hwnd);
    }));

    let (left_path, right_path, seam_ms) = await_rotation(&profile, &folder, armed)?;
    // Shut down just the capture engine. The normal shutdown drains the muxer and
    // files the successor. IPC and the library stay up for the production CutRange.
    profile.shared.engine_tx.send(EngineCmd::Shutdown)?;
    profile.engine.take().context("Missing hourly recorder worker")?
        .join().map_err(|_| anyhow::anyhow!("Hourly recorder panicked during shutdown"))?;
    let capture_elapsed = armed.elapsed().as_secs_f64();
    ensure!((3604.0..=3655.0).contains(&capture_elapsed), "Unexpected capture time: {capture_elapsed:.2}s");
    ensure!(!profile.shared.status.lock().recording.active, "Recorder is still active");
    profile.client.call(Request::RescanLibrary, REQUEST_TIMEOUT)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let (left_row, right_row) = loop {
        let mut rows = db.list_recordings()?;
        rows.sort_by_key(|row| row.start_ms);
        if rows.len() == 2 && rows.iter().all(|row| row.probed && !row.is_live()) {
            let right = rows.pop().context("Missing successor recording")?;
            let left = rows.pop().context("Missing first recording")?;
            break (left, right);
        }
        ensure!(Instant::now() < deadline, "Expected exactly two finalized native recordings, found {}", rows.len());
        thread::sleep(Duration::from_millis(50));
    };
    ensure!(
        Path::new(&left_row.path) == left_path && Path::new(&right_row.path) == right_path
            && right_row.start_ms == seam_ms,
        "Indexed recordings do not match the live rollover"
    );
    let hour_ms = seam_ms - left_row.start_ms;
    ensure!((HOUR_MS..=HOUR_MS + 1_000).contains(&hour_ms), "Wrong archive rollover: {hour_ms}ms");
    ensure!((4.0..=9.0).contains(&right_row.duration), "Unexpected successor duration: {:.3}s", right_row.duration);
    let media_bytes = std::fs::metadata(&left_path)?.len() + std::fs::metadata(&right_path)?.len();
    ensure!(media_bytes <= MAX_BYTES, "Finalized media exceeded {MAX_BYTES} bytes");

    let from_ms = seam_ms - SIDE_MS;
    let job = profile.run_job(Request::CutRange {
        from_ms,
        to_ms: seam_ms + SIDE_MS,
        title: "Native one-hour archive seam".into(),
        game_id: None,
        category_ids: Vec::new(),
        mix: None,
        audio_edits: Vec::new(),
    })?;
    let output = PathBuf::from(job.output.context("Missing cut file")?);
    let clip = db.clip(job.clip_id.context("Missing clip ID")?)?.context("Cut is missing from the library")?;
    ensure!(
        clip.source_start_ms == Some(from_ms) && Path::new(&clip.path) == output
            && output.canonicalize()?.starts_with(dir.join("clips").canonicalize()?),
        "Cut timestamp or isolated library path differs"
    );

    let left = Mp4Reader::open(&left_path)?;
    let right = Mp4Reader::open(&right_path)?;
    let cut = Mp4Reader::open(&output)?;
    let (li, ri, ci) = (probe_reader(&left), probe_reader(&right), probe_reader(&cut));
    ensure!(li.fragmented && ri.fragmented && !ci.fragmented, "Expected fragmented sources and a flat clip");
    ensure!(
        (li.start_ms, ri.start_ms, ci.start_ms) == (Some(left_row.start_ms), Some(seam_ms), Some(from_ms)),
        "Embedded source or clip timestamp differs from the index"
    );
    ensure!((ci.duration - 4.0).abs() <= 0.022, "Clip duration: {:.6}s", ci.duration);

    let videos = [left.video(), right.video(), cut.video()];
    let [Some(lv), Some(rv), Some(cv)] = videos else { anyhow::bail!("Missing video track"); };
    verify_track([&left, &right, &cut], [lv, rv, cv], hour_ms as u64, true)?;
    for info in [&li, &ri, &ci] {
        ensure!(
            info.audio.iter().map(|track| &track.role).eq([&TrackRole::Full, &TrackRole::Mic]),
            "Expected only the full-mix and microphone AAC tracks"
        );
    }
    for i in 0..2 {
        let l = left.track_index(li.audio[i].track_id).context("Missing first audio track")?;
        let r = right.track_index(ri.audio[i].track_id).context("Missing successor audio track")?;
        let c = cut.track_index(ci.audio[i].track_id).context("Missing clip audio track")?;
        verify_track([&left, &right, &cut], [l, r, c], hour_ms as u64, false)?;
        let pcm = cv_media::audioread::read_range(&cut, c, 1.0, 3.0)?;
        ensure!(!pcm.is_empty() && pcm.iter().all(|v| v.abs() < 0.001), "Captured audio must be silent");
    }
    let first = cv_media::thumb::keyframe_at(&cut, 0.5)?;
    let later = cv_media::thumb::keyframe_at(&cut, 2.5)?;
    let changed = first.nv12.iter().zip(later.nv12).filter(|(a, b)| a.abs_diff(*b) > 25).count();
    ensure!(changed > first.nv12.len() / 20, "The synthetic window did not visibly animate");

    println!("DECODER_INPUT {}", serde_json::json!({
        "left": left_path,
        "right": right_path,
        "clip": output,
        "hour_ms": hour_ms,
        "cut_from_ms": from_ms,
        "seam_ms": seam_ms
    }));
    profile.shutdown()?;
    println!("PASS after {capture_elapsed:.2}s: {hour_ms}ms first video file, {media_bytes} bytes of recordings");
    Ok(())
}

fn await_rotation(profile: &TestProfile, folder: &Path, armed: Instant) -> Result<(PathBuf, PathBuf, i64)> {
    let mut first = None;
    let mut last_written = 0;
    let mut last_progress = armed;
    let mut next_report = 0;
    loop {
        let elapsed = armed.elapsed().as_secs();
        ensure!(elapsed <= 3650, "Timed out waiting for the real hourly rollover and four-second tail");
        ensure!(!profile.dir.join("qa-stop-hourly").exists(), "Operator stopped the hourly verification");
        let status: Status = serde_json::from_value(profile.client.call(Request::Status, REQUEST_TIMEOUT)?)?;
        for _ in profile.events.try_iter() {}
        ensure!(
            last_progress.elapsed() < Duration::from_secs(25),
            "Recorder made no durable progress for 25s: {:?}", status.engine
        );
        if status.recording.active {
            let rec = &status.recording;
            let path = PathBuf::from(&rec.path);
            ensure!(path.parent() == Some(folder), "Unexpected archive destination: {}", path.display());
            ensure!(
                status.engine.capture == "Windows Graphics Capture" && status.mic.state == "disabled"
                    && status.engine.last_error.is_empty(),
                "Unexpected native capture state: {:?}, mic={}", status.engine, status.mic.state
            );
            ensure!(u64::try_from(rec.bytes)? <= MAX_BYTES, "Live media exceeded {MAX_BYTES} bytes");
            if rec.written_until_ms > last_written && rec.written_until_ms > rec.started_ms {
                last_written = rec.written_until_ms;
                last_progress = Instant::now();
            }
            let (left, started_ms) = first.get_or_insert_with(|| (path.clone(), rec.started_ms));
            if elapsed >= next_report {
                println!("Elapsed {elapsed}s, current file {:.2}s and {} bytes, dropped frames={}",
                    (rec.written_until_ms - rec.started_ms) as f64 / 1000.0, rec.bytes, status.engine.dropped_frames);
                next_report = elapsed + 60;
            }
            if &path != left {
                let shift = rec.started_ms - *started_ms;
                ensure!((HOUR_MS..=HOUR_MS + 1_000).contains(&shift), "Unexpected native rollover at {shift}ms");
                if rec.written_until_ms - rec.started_ms >= TAIL_MS {
                    return Ok((left.clone(), path, rec.started_ms));
                }
            }
        }
        thread::sleep(Duration::from_millis(300));
    }
}

fn verify_track(readers: [&Mp4Reader; 3], indexes: [usize; 3], hour_ms: u64, video: bool) -> Result<()> {
    let [left, right, cut] = readers;
    let [l, r, c] = indexes;
    let scale = if video { VIDEO_SCALE } else { AAC_SCALE };
    let step = if video { scale / u64::from(FPS) } else { AAC_FRAME };
    let seam = hour_ms * (scale / 1000);
    let side = SIDE_MS as u64 * (scale / 1000);
    let id = cut.tracks[c].id;
    for (reader, index) in readers.into_iter().zip(indexes) {
        ensure!(u64::from(reader.tracks[index].timescale) == scale, "Track {id}: unexpected clock");
    }
    let left_packets = left.samples(l, 0, left.end_ticks(l))?;
    let right_packets = right.samples(r, 0, right.end_ticks(r))?;
    let left_end = left_packets.last().context("First file has no packets")?.end();
    let right_first = right_packets.first().context("Successor has no packets")?.dts;
    let gap = (seam + right_first) as i64 - left_end as i64;
    println!("Track {id}: {} first-file packets and {} successor packets, seam gap={gap} ticks",
        left_packets.len(), right_packets.len());
    ensure!(gap == 0, "Track {id}: source files are discontinuous at the seam by {gap} ticks");
    ensure!(
        left_packets.windows(2).chain(right_packets.windows(2)).all(|pair| pair[0].end() == pair[1].dts),
        "Track {id}: source packet timestamps are discontinuous within one file"
    );

    let left_from = seam - side;
    let (start, preroll) = if video {
        ensure!(
            right_first == 0 && right_packets[0].sync && left_packets[0].dts == 0,
            "Video source origins or successor keyframe are wrong"
        );
        let key = left_packets.iter().rev().find(|sample| sample.sync && sample.dts <= left_from)
            .context("Missing video keyframe at or before the cut start")?;
        let preroll = left_from - key.dts;
        ensure!(
            cut.tracks[c].edit == Some((preroll as i64, side * 2)),
            "Video presentation does not begin at the requested source timestamp"
        );
        (key.dts, preroll)
    } else {
        ensure!(right_first < step && cut.tracks[c].edit.is_none(), "Track {id}: unexpected AAC seam phase or cut edit");
        // Ordinary unedited native AAC chooses the packet nearest the origin.
        let first = left_packets.iter().find(|sample| sample.dts >= left_from - step / 2)
            .context("Missing AAC packet near the cut start")?;
        (first.dts, 0)
    };
    let expected: Vec<_> = left_packets.iter().filter(|sample| sample.dts >= start)
        .map(|sample| (left, sample, sample.dts - start))
        .chain(right_packets.iter().take_while(|sample| sample.dts < side)
            .map(|sample| (right, sample, seam + sample.dts - start)))
        .collect();
    let actual = cut.samples(c, 0, cut.end_ticks(c))?;
    ensure!(actual.len() == expected.len() && !actual.is_empty(),
        "Track {id}: expected {} source packets, found {}", expected.len(), actual.len());
    if video {
        let visible = actual.iter().filter(|sample| sample.dts >= preroll).count();
        ensure!(visible == 4 * FPS as usize, "A 4s native video cut must contain {} visible packets, found {visible}", 4 * FPS);
    }
    let mut previous_end = 0;
    for (i, ((source, sample, dts), found)) in expected.into_iter().zip(&actual).enumerate() {
        ensure!(
            found.dts == dts && dts == previous_end && found.cts == 0 && sample.cts == 0
                && found.duration == sample.duration && found.sync == sample.sync,
            "Track {id} packet {i}: source-to-cut timing differs at expected DTS {dts}: {found:?}"
        );
        if dts >= preroll {
            ensure!(u64::from(sample.duration) == step, "Track {id} packet {i}: expected {step} ticks at DTS {dts}");
        }
        ensure!(source.read(sample)? == cut.read(found)?, "Track {id} packet {i}: encoded bytes differ at DTS {dts}");
        previous_end = found.end();
    }
    println!("Track {id}: matched {} source packets in the cut", actual.len());
    Ok(())
}
