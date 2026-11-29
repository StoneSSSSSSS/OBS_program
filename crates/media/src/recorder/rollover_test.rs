//! Drive the actual recorder muxer across its hourly rollover without capture.

use super::*;
use crate::mp4::reader::Mp4Reader;
use anyhow::ensure;

#[test]
fn simultaneous_segment_starts_keep_the_existing_file_and_each_writers_header() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let folder = directory.path();
    let start_ms = 1_700_000_000_123;
    let name = segment_name(start_ms);
    let existing = folder.join(&name);
    std::fs::write(&existing, b"existing recording")?;
    let barrier = std::sync::Barrier::new(8);
    let files = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8).map(|index| {
            let ready = &barrier;
            let name = name.as_str();
            scope.spawn(move || -> Result<(PathBuf, String)> {
                let track = TrackSpec {
                    id: TRACK_FULL, timescale: 48_000,
                    codec: Codec::Aac { asc: crate::aac::asc_lc(48_000, 2), channels: 2, sample_rate: 48_000, avg_bitrate: 128_000 },
                    width: 0, height: 0, name: "Full mix".into(), enabled: true, default_duration: 1024,
                };
                let marker = format!("concurrent segment header {}", index);
                ready.wait();
                let (path, writer) = create_segment_writer(folder, name, start_ms, &[track], marker.as_bytes())?;
                let visible = std::fs::read(&path)?;
                ensure!(visible.windows(marker.len()).any(|window| window == marker.as_bytes()));
                writer.finish()?;
                Ok((path, marker))
            })
        }).collect();
        handles.into_iter().map(|handle| handle.join().expect("segment publisher panicked")).collect::<Result<Vec<_>>>()
    })?;
    assert_eq!(std::fs::read(&existing)?, b"existing recording");
    let mut names = std::collections::HashSet::new();
    for (path, marker) in files {
        assert!(names.insert(path.clone()), "writers shared {}", path.display());
        assert!(std::fs::read(path)?.windows(marker.len()).any(|window| window == marker.as_bytes()));
    }
    assert_eq!(names.len(), 8);
    assert_eq!(std::fs::read_dir(folder)?.count(), 9);
    Ok(())
}

const HOUR_S: u64 = 3600;
const SOURCE_BLOCK_S: u64 = 8;
const HNS_PER_S: u64 = 10_000_000;
const VIDEO_SCALE: u64 = 90_000;
const AUDIO_SCALE: u64 = 48_000;
const AUDIO_PHASE: u64 = 256;

#[test]
#[ignore = "Requires the project-local synthetic 40s MP4; writes a short-lived synthetic hour under QA"]
fn muxer_hourly_roll_preserves_video_and_straddling_audio() -> Result<()> {
    let qa = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.clipvault-local/qa").canonicalize()?;
    let fixture_path = PathBuf::from(std::env::var_os("CLIPVAULT_TEST_FIXTURE").context("Set CLIPVAULT_TEST_FIXTURE to the synthetic 40s MP4")?).canonicalize()?;
    ensure!(fixture_path.starts_with(&qa), "Fixture must be inside the project-local QA folder");
    let folder = tempfile::Builder::new().prefix("muxer-hourly-").tempdir_in(&qa)?;
    let source = Mp4Reader::open(&fixture_path)?;
    let video = source.video().context("Fixture has no video")?;
    let audio = *source.audio().first().context("Fixture has no audio")?;
    let track = &source.tracks[video];
    let Codec::H264 { avcc, .. } = &track.codec else { anyhow::bail!("Fixture must be H.264"); };
    let (_, sps, pps) = crate::h264::parse_avcc(avcc).context("Invalid fixture H.264 configuration")?;
    let sps = sps.first().context("Fixture SPS is missing")?;
    let pps = pps.first().context("Fixture PPS is missing")?;
    ensure!(u64::from(track.timescale) == VIDEO_SCALE && u64::from(source.tracks[audio].timescale) == AUDIO_SCALE);

    let (send, receive) = unbounded();
    let epoch = Epoch::now();
    let mut muxer = Muxer::new(Arc::new(Shared {
        window_test: None,
        cfg: Mutex::new(RecorderConfig {
            folder: folder.path().to_path_buf(),
            segment_secs: HOUR_S as u32,
            fps: 25,
            mic: None,
            record_apps: false,
            ..Default::default()
        }),
        status: Mutex::new(RecorderStatus::default()),
        stop: AtomicBool::new(false),
        force_key: AtomicBool::new(false),
        epoch,
        events: send,
    }));

    // Write an entire hour with 8s blocks, using a distinct second block
    // after the rollover. AAC phase remains continuous through every block.
    for elapsed in (0..(HOUR_S + SOURCE_BLOCK_S)).step_by(SOURCE_BLOCK_S as usize) {
        let fixture_from = if elapsed < HOUR_S { 0 } else { SOURCE_BLOCK_S };
        let fixture_to = fixture_from + SOURCE_BLOCK_S;
        let video_samples = source.samples(video, fixture_from * VIDEO_SCALE, fixture_to * VIDEO_SCALE)?;
        let audio_samples = source.samples(audio, fixture_from * AUDIO_SCALE, fixture_to * AUDIO_SCALE)?;
        ensure!(video_samples.first().is_some_and(|first| first.sync && first.dts == fixture_from * VIDEO_SCALE));
        ensure!(video_samples.last().is_some_and(|last| last.end() == fixture_to * VIDEO_SCALE));
        ensure!(audio_samples.first().is_some_and(|first| first.dts == fixture_from * AUDIO_SCALE));
        ensure!(audio_samples.last().is_some_and(|last| last.end() == fixture_to * AUDIO_SCALE));
        let audio_queue = muxer.audio.entry(AudioTrack::Full).or_default();
        for sample in &audio_samples {
            audio_queue.push_back(AudioPacket {
                track: AudioTrack::Full,
                pos: (elapsed * AUDIO_SCALE + sample.dts - fixture_from * AUDIO_SCALE + AUDIO_PHASE) as i64,
                data: source.read(sample)?,
            });
        }

        let at_hns = |dts| epoch.hns + ((elapsed * VIDEO_SCALE + dts - fixture_from * VIDEO_SCALE) * HNS_PER_S / VIDEO_SCALE) as i64;
        let gop_starts: Vec<_> = video_samples.iter().enumerate().filter_map(|(index, sample)| sample.sync.then_some(index))
            .chain(std::iter::once(video_samples.len())).collect();
        for bounds in gop_starts.windows(2) {
            let (from, to) = (bounds[0], bounds[1]);
            let packets = video_samples[from..to].iter().map(|sample| Ok(VideoPacket {
                time_hns: at_hns(sample.dts),
                data: source.read(sample)?,
                key: sample.sync,
                sps: sample.sync.then(|| sps.clone()),
                pps: sample.sync.then(|| pps.clone()),
                width: track.width,
                height: track.height,
            })).collect::<Result<Vec<_>>>()?;
            let end = video_samples.get(to).map_or(fixture_to * VIDEO_SCALE, |next| next.dts);
            muxer.write_gop(Gop { start: at_hns(video_samples[from].dts), packets }, at_hns(end))?;
        }
    }
    let last = muxer.seg.take().context("No final recording segment")?;
    muxer.finish_segment(last);
    let segments: Vec<_> = receive.try_iter().filter_map(|event| match event {
        RecEvent::SegmentFinished { path, start_ms, duration_s, .. } => Some((path, start_ms, duration_s)),
        _ => None,
    }).collect();
    ensure!(segments.len() == 2, "Expected two segments, got {segments:?}");
    ensure!((segments[0].2 - HOUR_S as f64).abs() < 0.000_001, "Recorder did not roll after one hour");
    ensure!((segments[1].2 - SOURCE_BLOCK_S as f64).abs() < 0.000_001, "Recorder rolled at the wrong GOP");
    ensure!(segments[1].1 - segments[0].1 == (HOUR_S * 1000) as i64, "Embedded wall-clock rollover shifted: {segments:?}");

    let left = Mp4Reader::open(&segments[0].0)?;
    let right = Mp4Reader::open(&segments[1].0)?;
    ensure!(file_span(&segments[0].0)?.0 == segments[0].1);
    ensure!(file_span(&segments[1].0)?.0 == segments[1].1);
    for (source_index, id, scale, phase) in [(video, TRACK_VIDEO, VIDEO_SCALE, 0), (audio, TRACK_FULL, AUDIO_SCALE, AUDIO_PHASE)] {
        let left_index = left.track_index(id).context("Left track missing")?;
        let right_index = right.track_index(id).context("Right track missing")?;
        let seam = HOUR_S * scale;
        let phase_at_dts = |dts| dts + phase;
        // Compare original packets from both sides in a narrow range around
        // the split, mapping their decode timestamps to the native recorder.
        let expected = source.samples(source_index, 6 * scale, 10 * scale)?;
        let left_packets = left.samples(left_index, seam - 2 * scale + phase, seam)?;
        let right_packets = right.samples(right_index, 0, 2 * scale + phase)?;
        let actual: Vec<_> = left_packets.iter().map(|sample| (sample, &left, 0))
            .chain(right_packets.iter().map(|sample| (sample, &right, seam))).collect();
        ensure!(left_packets.len() > 1 && right_packets.len() > 1, "Expected packets on both sides");
        ensure!(left.read(left_packets.last().unwrap())? != right.read(&right_packets[0])?, "Fixture payloads must distinguish the seam");
        ensure!(left_packets.last().unwrap().end() == seam + right_packets[0].dts, "Tracks are discontinuous at the seam");
        if id == TRACK_FULL {
            ensure!(left_packets.last().unwrap().end() > seam && right_packets[0].dts == AUDIO_PHASE, "AAC packet did not straddle the split");
        }
        ensure!(expected.len() == actual.len(), "Track {id}: expected {} packets, got {}", expected.len(), actual.len());
        for (expected, (sample, reader, base)) in expected.iter().zip(actual) {
            let dts = phase_at_dts((HOUR_S - SOURCE_BLOCK_S) * scale + expected.dts);
            ensure!((sample.dts + base, sample.duration, sample.sync) == (dts, expected.duration, expected.sync),
                "Track {id}: timing diverged at output DTS {dts}");
            ensure!(reader.read(sample)? == source.read(expected)?, "Track {id}: payload diverged at output DTS {dts}");
        }
    }
    Ok(())
}

const ROLLOVER_CHILD_PROFILE: &str = "CLIPVAULT_TEST_ROLLOVER_CHILD_PROFILE";

#[test]
fn muxer_status_stays_active_during_rollover_and_clears_on_failure_or_stop() -> Result<()> {
    // The recorder also writes waveform files. Keep those writes isolated without
    // changing the process-wide profile used by other parallel tests.
    let Some(child_profile) = std::env::var_os(ROLLOVER_CHILD_PROFILE) else {
        let temp = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "recorder::rollover_test::muxer_status_stays_active_during_rollover_and_clears_on_failure_or_stop", "--nocapture"])
            .env(ROLLOVER_CHILD_PROFILE, temp.path())
            .env("CLIPVAULT_DATA_DIR", temp.path())
            .output()?;
        ensure!(output.status.success(),
            "Isolated muxer status test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return Ok(());
    };
    let root = PathBuf::from(child_profile);
    ensure!(cv_core::paths::data_dir() == root);

    let (mut muxer, _) = status_muxer(root.join("healthy"));
    write_status_gop(&mut muxer, 0)?;
    let first = muxer.sh.status.lock().clone();
    write_status_gop(&mut muxer, 1)?;
    let second = muxer.sh.status.lock().clone();
    ensure!(first.path != second.path && second.path.is_some());
    ensure!(first.written_until_ms == second.segment_start_ms);
    ensure!(second.written_until_ms == second.segment_start_ms + 1_000);
    let shared = muxer.sh.clone();
    let (send, receive) = bounded(1);
    send.send(MuxMsg::Stop)?;
    muxer.run(receive);
    ensure!(shared.status.lock().path.is_none(), "Stopping left a live recording path");
    for status in [&first, &second] {
        let path = status.path.as_deref().context("Missing recorded file")?;
        let reader = Mp4Reader::open(path)?;
        let video = reader.video().context("Missing video track")?;
        let samples = reader.samples(video, 0, VIDEO_SCALE)?;
        ensure!(samples.len() == 20 && samples[0].dts == 0 && samples[19].end() == VIDEO_SCALE);
        ensure!(samples.windows(2).all(|pair| pair[0].end() == pair[1].dts));
    }

    let (mut muxer, _) = status_muxer(root.join("handoff"));
    write_status_gop(&mut muxer, 0)?;
    let before = muxer.sh.status.lock().clone();
    // Observe the exact point after closing the old file and before the
    // replacement file opens. No thread timing or capture device is involved.
    let closed = muxer.seg.take().context("Missing segment for rollover")?;
    muxer.finish_segment(closed);
    let during = muxer.sh.status.lock().clone();
    ensure!(during.path == before.path, "Finalizing during rollover cleared the active path");
    ensure!(during.segment_start_ms == before.segment_start_ms && during.written_until_ms == before.written_until_ms);
    ensure!(file_span(during.path.as_deref().context("Missing prior segment")?)? == (before.segment_start_ms, 1.0));

    let (mut muxer, events) = status_muxer(root.join("failure"));
    write_status_gop(&mut muxer, 0)?;
    let written_before_failure = muxer.sh.status.lock().written_until_ms;
    let blocked_folder = root.join("existing-file");
    std::fs::write(&blocked_folder, b"Cannot open a new segment beneath a file")?;
    muxer.sh.cfg.lock().folder = blocked_folder;
    muxer.gops.extend([status_gop(muxer.sh.epoch.hns, 1), status_gop(muxer.sh.epoch.hns, 2)]);
    muxer.watermark = 2 * AUDIO_SCALE as i64;
    muxer.write_ready(false);
    let failed = muxer.sh.status.lock().clone();
    ensure!(failed.path.is_none(), "A genuine segment-open failure left a stale active path");
    ensure!(failed.written_until_ms == written_before_failure, "Reported durable progress past the failed rollover");
    ensure!(muxer.seg.is_none() && muxer.retry_at.is_some());
    ensure!(events.try_iter().any(|event| matches!(event, RecEvent::Warning(message) if message.starts_with("Recording write failed:"))));
    Ok(())
}

fn status_muxer(folder: PathBuf) -> (Muxer, Receiver<RecEvent>) {
    let (events, receive) = unbounded();
    let muxer = Muxer::new(Arc::new(Shared {
        cfg: Mutex::new(RecorderConfig {
            folder,
            segment_secs: 1,
            fps: 20,
            mic: None,
            record_apps: false,
            ..Default::default()
        }),
        window_test: None,
        status: Mutex::new(RecorderStatus { running: true, ..Default::default() }),
        stop: AtomicBool::new(false),
        force_key: AtomicBool::new(false),
        epoch: Epoch::now(),
        events,
    }));
    (muxer, receive)
}

fn status_gop(epoch_hns: i64, elapsed: i64) -> Gop {
    let start = epoch_hns + elapsed * HNS_PER_S as i64;
    let packets = (0..20).map(|frame| VideoPacket {
        time_hns: start + frame * (HNS_PER_S as i64 / 20),
        data: vec![0, 0, 0, 2, if frame == 0 { 0x65 } else { 0x41 }, frame as u8],
        key: frame == 0,
        sps: (frame == 0).then(|| vec![0x67, 0x64, 0, 0x1f]),
        pps: (frame == 0).then(|| vec![0x68, 0xee, 0x3c, 0x80]),
        width: 16,
        height: 16,
    }).collect();
    Gop { start, packets }
}

fn write_status_gop(muxer: &mut Muxer, elapsed: i64) -> Result<()> {
    let gop = status_gop(muxer.sh.epoch.hns, elapsed);
    let end = gop.start + HNS_PER_S as i64;
    muxer.write_gop(gop, end)
}
