//! Controlled IPC regression for both queued and running recording saves.

use super::*;
use cv_media::mp4::reader::Mp4Reader;

fn cut_request(from_ms: i64, to_ms: i64) -> Request {
    Request::CutRange {
        from_ms, to_ms, title: String::new(), game_id: None,
        category_ids: vec![], mix: None, audio_edits: vec![],
    }
}

fn queue(profile: &TestProfile, request: Request) -> Result<u64> {
    profile.client.call(request, REQUEST_TIMEOUT)?["job_id"].as_u64().context("missing job ID")
}

fn terminal(profile: &TestProfile, id: u64, state: &str) -> Result<JobInfo> {
    let deadline = Instant::now() + JOB_TIMEOUT;
    loop {
        if let Event::Job { job } = profile.events.recv_deadline(deadline)? {
            if job.id == id && job.state != "queued" && job.state != "running" {
                ensure!(job.state == state, "Job {id} {}: {}", job.state, job.message);
                return Ok(job);
            }
        }
    }
}

fn poll(mut condition: impl FnMut() -> Result<bool>, description: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition()? {
        ensure!(Instant::now() < deadline, "{description}");
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn archived_row(db: &Db, path: &Path) -> Result<Option<Recording>> {
    Ok(db.list_recordings()?.into_iter()
        .find(|recording| recording.probed && Path::new(&recording.path) == path))
}

#[test]
#[ignore = "Requires a synthetic native ClipVault MP4, fresh workspace profile and loopback"]
fn queued_and_running_recording_saves_hold_exact_sources() -> Result<()> {
    let (arrived_tx, arrived) = crossbeam_channel::unbounded();
    let (resume, resume_rx) = crossbeam_channel::bounded(0);
    let profile = TestProfile::with_workers(true, waves::run, move |shared, rx| {
        jobs::run_with_progress(shared, rx, |id, progress| {
            if progress == 0.0 && arrived_tx.send(id).is_ok() {
                let _ = resume_rx.recv_timeout(JOB_TIMEOUT);
            }
        });
    })?;

    let seed = Path::new(&profile.recording.path);
    let dir = seed.parent().context("seed directory")?;
    let media = Mp4Reader::open(seed)?;
    let info = cv_media::probe::probe_reader(&media);
    ensure!(info.fragmented && info.start_ms.is_some(), "the fixture must be a native fragmented MP4");
    let video = media.video_duration_secs().context("fixture picture")?;
    let video_ms = (video * 1000.0).round() as i64;
    drop(media);

    let write_segment = |start| -> Result<PathBuf> {
        let path = dir.join(cv_media::recorder::segment_name(start));
        std::fs::copy(seed, &path)?;
        Ok(path)
    };
    let start = 1_705_320_000_000_i64;
    let next = start + video.ceil() as i64 * 1000;
    let retry_start = next + 90_000;
    let first = write_segment(start)?;
    let second = write_segment(next)?;
    let retry_path = write_segment(retry_start)?;
    let expired = write_segment(retry_start + 90_000)?;
    let db = Db::open_default()?;
    let rescan = || profile.client.call(Request::RescanLibrary, REQUEST_TIMEOUT);
    rescan()?;
    poll(|| {
        for path in [&first, &second, &retry_path, &expired] {
            if archived_row(&db, path)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }, "the library did not index the archive fixtures")?;
    let first_row = archived_row(&db, &first)?.context("first archive source")?;
    let second_row = archived_row(&db, &second)?.context("second archive source")?;
    let retry_row = archived_row(&db, &retry_path)?.context("retry source")?;

    let blocked = queue(&profile, cut_request(profile.recording.start_ms + 4_000, profile.recording.start_ms + 10_000))?;
    ensure!(arrived.recv_timeout(JOB_TIMEOUT)? == blocked);
    let from_ms = first_row.start_ms + video_ms - 4_000;
    let to_ms = second_row.start_ms + 8_000;
    {
        // The file already contains the fixture; the service has only
        // published four seconds as durable at the edge of this range.
        let _library = profile.shared.library_lock.lock();
        db.upsert_recording(&second_row.path, second_row.start_ms, second_row.size, "recording")?;
        *profile.shared.live_path.lock() = Some(second.clone());
        profile.shared.update_status(|status| {
            status.recording.active = true;
            status.recording.path = second_row.path.clone();
            status.recording.started_ms = second_row.start_ms;
            status.recording.written_until_ms = second_row.start_ms + 4_000;
            status.recording.bytes = second_row.size;
        });
    }
    let cut_id = queue(&profile, cut_request(from_ms, to_ms))?;
    {
        // Simulate the status/index handoff after the current file closes.
        // The queued cut must keep its original four seconds from this file.
        let _library = profile.shared.library_lock.lock();
        let id = db.upsert_recording(&second_row.path, second_row.start_ms, second_row.size, "complete")?;
        db.set_recording_probe(id, second_row.start_ms, second_row.duration, second_row.audio_tracks, true, second_row.probe_filetime)?;
        *profile.shared.live_path.lock() = None;
        profile.shared.update_status(|status| status.recording = Default::default());
    }
    let missing = profile.client.call(cut_request(start - 30_000, start - 20_000), REQUEST_TIMEOUT);
    ensure!(missing.is_err(), "an empty selection was accepted while the worker was blocked");

    let export_request = || Request::Export {
        source: ExportSource::Recording { from_ms: retry_row.start_ms + 3_000, to_ms: retry_row.start_ms + 11_000 },
        range: None, mix: MixSettings::default(), edits: None, target_size_mb: None, title: "Archive retry".into(),
    };
    let cancelled = queue(&profile, export_request())?;
    ensure!(profile.client.call(Request::CancelJob { id: cancelled }, REQUEST_TIMEOUT)?["cancelled"] == true);
    ensure!(terminal(&profile, cancelled, "cancelled")?.output.is_none());
    {
        // An actual rename proves the blocked worker never had to receive the
        // cancelled request to release its Windows handle.
        let _library = profile.shared.library_lock.lock();
        let moved = retry_path.with_extension("held-check");
        std::fs::rename(&retry_path, &moved)?;
        std::fs::rename(&moved, &retry_path)?;
    }
    let retry = queue(&profile, export_request())?;

    let keep = |id, keep| profile.client.call(Request::KeepRecording { recording_id: id, keep }, REQUEST_TIMEOUT);
    keep(second_row.id, true)?;
    let marked = db.recording(second_row.id)?.context("kept archive row")?;
    ensure!(marked.kept && Path::new(&marked.path) == second.as_path());
    keep(second_row.id, false)?;
    keep(second_row.id, true)?;

    profile.shared.cfg.write().recording.max_age_days = 1;
    rescan()?;
    poll(|| Ok(!expired.exists()), "retention did not run while the recorded cut was queued")?;
    ensure!(first.is_file() && second.is_file() && retry_path.is_file());
    ensure!(std::fs::remove_file(&first).is_err(), "a queued recording source could be deleted");

    resume.send_timeout((), REQUEST_TIMEOUT)?;
    ensure!(arrived.recv_timeout(JOB_TIMEOUT)? == cut_id);
    let expired_during_render = write_segment(retry_start + 180_000)?;
    rescan()?;
    poll(|| Ok(!expired_during_render.exists()), "retention did not run while the cut was writing")?;
    ensure!(first.is_file() && second.is_file());
    ensure!(std::fs::remove_file(&first).is_err(), "a rendering recording source could be deleted");
    resume.send_timeout((), REQUEST_TIMEOUT)?;
    let cut = terminal(&profile, cut_id, "done")?;
    let cut_video = Mp4Reader::open(Path::new(cut.output.as_deref().context("cut output")?))?
        .video_duration_secs().context("cut picture")?;
    ensure!((cut_video - 8.0).abs() < 0.05, "queued-to-running cut returned {cut_video}s");

    ensure!(arrived.recv_timeout(JOB_TIMEOUT)? == retry);
    ensure!(std::fs::remove_file(&retry_path).is_err());
    resume.send_timeout((), REQUEST_TIMEOUT)?;
    let export = terminal(&profile, retry, "done")?;
    let export_video = Mp4Reader::open(Path::new(export.output.as_deref().context("export output")?))?
        .video_duration_secs().context("export picture")?;
    ensure!((export_video - 8.0).abs() < 0.05, "retried export returned {export_video}s");

    rescan()?;
    poll(|| Ok(!first.exists() && !retry_path.exists()
        && db.recording(second_row.id)?.is_some_and(|row| Path::new(&row.path) != second.as_path()
            && Path::new(&row.path).is_file())),
        "released inputs did not return to retention and Keep")?;
    let kept = db.recording(second_row.id)?.context("Keep lost the recording ID")?;
    let kept_path = Path::new(&kept.path);
    ensure!(kept.kept && kept_path.starts_with(dir.join("Kept")) && kept_path.is_file());

    profile.shared.cfg.write().recording.max_age_days = 0;
    let kept_selection = || cut_request(kept.start_ms + 1_000, kept.start_ms + 4_000);
    let rendering = queue(&profile, kept_selection())?;
    ensure!(arrived.recv_timeout(JOB_TIMEOUT)? == rendering);
    ensure!(keep(kept.id, false).is_err() && kept_path.is_file());
    ensure!(profile.client.call(Request::CancelJob { id: rendering }, REQUEST_TIMEOUT)?["cancelled"] == true);
    ensure!(keep(kept.id, false).is_err(), "cancelling released a source still in the renderer");
    resume.send_timeout((), REQUEST_TIMEOUT)?;
    ensure!(terminal(&profile, rendering, "cancelled")?.output.is_none());

    let after_cancel = queue(&profile, kept_selection())?;
    ensure!(arrived.recv_timeout(JOB_TIMEOUT)? == after_cancel);
    resume.send_timeout((), REQUEST_TIMEOUT)?;
    terminal(&profile, after_cancel, "done")?;
    keep(kept.id, false)?;
    ensure!(!kept_path.exists() && db.recording(kept.id)?.is_some_and(|row| !row.kept));
    profile.shutdown()
}

#[test]
#[ignore = "Requires a synthetic ClipVault MP4, fresh workspace profile and loopback"]
fn recording_submit_releases_source_when_worker_is_disconnected() -> Result<()> {
    let (closed, wait) = crossbeam_channel::bounded(1);
    let profile = TestProfile::with_workers(true, waves::run, move |_, rx| {
        drop(rx);
        let _ = closed.send(());
    })?;
    wait.recv_timeout(REQUEST_TIMEOUT)?;
    let from_ms = profile.recording.start_ms + 4_000;
    let error = profile.client.call(cut_request(from_ms, from_ms + 4_000), REQUEST_TIMEOUT)
        .expect_err("a disconnected worker accepted the recording selection");
    ensure!(format!("{error:#}").contains("worker is unavailable"));
    ensure!(profile.shared.jobs.lock().is_empty());
    ensure!(profile.shared.recording_sources.keys().is_empty());
    let path = Path::new(&profile.recording.path);
    let temp = path.with_extension("rename-check");
    {
        let _library = profile.shared.library_lock.lock();
        std::fs::rename(path, &temp)?;
        std::fs::rename(temp, path)?;
    }
    profile.shutdown()
}
