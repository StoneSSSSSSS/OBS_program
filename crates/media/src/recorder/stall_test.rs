//! Timestamp and packet retention regression for the recorder muxer.

use super::*;
use crate::mf::aac::FRAME;
use crate::mp4::reader::Mp4Reader;
use anyhow::ensure;

const CHILD_PROFILE: &str = "CLIPVAULT_TEST_STALL_CHILD_PROFILE";
const PROFILE_PREFIX: &str = "clipvault-native-stall-";
const HNS_PER_MS: i64 = 10_000;
const VIDEO_PER_MS: u64 = 90;
const AAC_PER_MS: i64 = 48;

#[test]
fn muxer_preserves_stall_timestamps_and_surviving_audio() -> Result<()> {
    let scratch = std::env::temp_dir().canonicalize()?;
    let Some(child_profile) = std::env::var_os(CHILD_PROFILE) else {
        let folder = tempfile::Builder::new().prefix(PROFILE_PREFIX).tempdir_in(&scratch)?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "recorder::stall_test::muxer_preserves_stall_timestamps_and_surviving_audio", "--nocapture"])
            .env(CHILD_PROFILE, folder.path())
            .env("CLIPVAULT_DATA_DIR", folder.path())
            .output()?;
        ensure!(output.status.success(), "Isolated muxer stall test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return Ok(());
    };
    let root = PathBuf::from(child_profile).canonicalize()?;
    ensure!(root.parent() == Some(scratch.as_path()) && root.file_name()
        .and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(PROFILE_PREFIX)));
    ensure!(cv_core::paths::data_dir().canonicalize()? == root);

    // Exercise the shared archive/rolling muxer at both an hourly and a
    // short segment target, where the stall itself controls rollover.
    for segment_secs in [3600, 60] {
        let (mut muxer, events) = test_muxer(root.join(format!("continuous-audio-{segment_secs}")), segment_secs);
        let full: Vec<_> = (0..5000 * AAC_PER_MS).step_by(FRAME).collect();
        let mic: Vec<_> = (0..5000 * AAC_PER_MS).step_by(2 * FRAME).collect();
        let slot = [2000 * AAC_PER_MS, 4000 * AAC_PER_MS];
        queue_audio(&mut muxer, AudioTrack::Full, &full);
        queue_audio(&mut muxer, AudioTrack::Mic, &mic);
        queue_audio(&mut muxer, AudioTrack::Slot(0), &slot);
        let (send, receive) = bounded(1);
        muxer.waiters.push((muxer.sh.epoch.hns + 4000 * HNS_PER_MS, send));
        push_gop(&mut muxer, (0..1000).step_by(20));
        push_gop(&mut muxer, (5000..6000).step_by(20));
        muxer.watermark = 6000 * AAC_PER_MS;
        muxer.write_ready(false);
        let before = muxer.sh.status.lock().clone();
        ensure!(before.written_until_ms == before.segment_start_ms + 5000);
        ensure!(receive.try_recv()? == before.written_until_ms);
        push_gop(&mut muxer, [6000]);
        muxer.write_ready(false);
        let after = muxer.sh.status.lock().clone();
        ensure!(before.path == after.path && after.written_until_ms == before.written_until_ms + 1000);
        finish(&mut muxer)?;
        let finished = one_finished(&events)?;
        let reader = Mp4Reader::open(&finished.0)?;
        let video = reader.video().context("Missing video")?;
        let last = reader.samples(video, 980 * VIDEO_PER_MS, 5001 * VIDEO_PER_MS)?;
        ensure!(last.len() == 2 && last[0].dts == 980 * VIDEO_PER_MS);
        ensure!(last[0].end() == 5000 * VIDEO_PER_MS && last[1].dts == 5000 * VIDEO_PER_MS && last[1].sync);
        ensure!(reader.read(&last[0])? == picture_payload(980, false));
        assert_aac(&reader, TRACK_FULL, &full)?;
        assert_aac(&reader, TRACK_MIC, &mic)?;
        assert_aac(&reader, FIRST_SLOT_TRACK, &slot)?;
    }

    // No audio, and partial audio plus a sparse app packet. A late isolated
    // AAC packet must remain usable by cut(), which limits cuts to video time.
    for slot in [vec![], vec![120 * FRAME as i64]] {
        let (mut muxer, events) = test_muxer(root.join(format!("between-gops-{}", slot.len())), 3600);
        let full: Vec<_> = if slot.is_empty() { vec![] } else { (0..100 * FRAME as i64).step_by(FRAME).collect() };
        queue_audio(&mut muxer, AudioTrack::Full, &full);
        queue_audio(&mut muxer, AudioTrack::Slot(0), &slot);
        let (send, receive) = bounded(1);
        muxer.waiters.push((muxer.sh.epoch.hns + 4000 * HNS_PER_MS, send));
        push_gop(&mut muxer, (0..1000).step_by(20));
        push_gop(&mut muxer, (5000..6000).step_by(20));
        muxer.watermark = 6000 * AAC_PER_MS;
        muxer.write_ready(false);
        let before = muxer.sh.status.lock().clone();
        let expected = slot.last().map_or(1000 * HNS_PER_MS, |p| frames_to_hns(*p + FRAME as i64));
        ensure!(before.written_until_ms == before.segment_start_ms + expected / HNS_PER_MS);
        ensure!(matches!(receive.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)));

        push_gop(&mut muxer, [6000]);
        muxer.write_ready(false);
        let after = muxer.sh.status.lock().clone();
        ensure!(after.path != before.path);
        ensure!(after.written_until_ms == after.segment_start_ms + 1000);
        ensure!(receive.try_recv()? == after.written_until_ms);
        let first = one_finished(&events)?;
        ensure!(first.1 == before.segment_start_ms && (first.2 - expected as f64 / 1e7).abs() < 1e-7);
        let reader = Mp4Reader::open(&first.0)?;
        ensure!((reader.duration_secs() - first.2).abs() < 1.0 / 90_000.0);
        let video = reader.video().context("Missing video")?;
        ensure!(reader.samples(video, 4000 * VIDEO_PER_MS, 5000 * VIDEO_PER_MS)?.is_empty());
        assert_aac(&reader, TRACK_FULL, &full)?;
        assert_aac(&reader, FIRST_SLOT_TRACK, &slot)?;
        finish(&mut muxer)?;
        let next = one_finished(&events)?;
        ensure!(next.1 - first.1 >= 4750, "Recovery segment lost the wall-clock gap");
        let reader = Mp4Reader::open(&next.0)?;
        let video = reader.video().context("Missing recovery video")?;
        let samples = reader.samples(video, 0, 1000 * VIDEO_PER_MS)?;
        ensure!(samples.len() == 50 && samples[0].dts == 0 && samples[0].sync);
        ensure!(reader.read(&samples[0])? == picture_payload(5000, true));
    }

    // Recovery in the same GOP may be a dependent P picture. Give its run
    // a new decode base without splitting the file or promoting the picture.
    let (mut muxer, events) = test_muxer(root.join("within-gop"), 3600);
    let full = [60 * FRAME as i64, 61 * FRAME as i64];
    queue_audio(&mut muxer, AudioTrack::Full, &full);
    push_gop(&mut muxer, (0..1000).step_by(20).chain((5000..6000).step_by(20)));
    push_gop(&mut muxer, [6000]);
    muxer.watermark = 6000 * AAC_PER_MS;
    muxer.write_ready(false);
    finish(&mut muxer)?;
    let recorded = one_finished(&events)?;
    ensure!(recorded.2 == 6.0);
    let reader = Mp4Reader::open(&recorded.0)?;
    let video = reader.video().context("Missing video")?;
    let samples = reader.samples(video, 0, 6000 * VIDEO_PER_MS)?;
    let expected: Vec<_> = (0..1000).step_by(20).chain((5000..6000).step_by(20)).collect();
    ensure!(samples.len() == expected.len());
    for (sample, at_ms) in samples.iter().zip(expected) {
        ensure!(sample.dts == at_ms as u64 * VIDEO_PER_MS, "Timestamp shifted at {at_ms}ms");
        ensure!(sample.sync == (at_ms == 0));
        ensure!(reader.read(sample)? == picture_payload(at_ms, at_ms == 0));
    }
    ensure!(reader.samples(video, 2000 * VIDEO_PER_MS, 5000 * VIDEO_PER_MS)?.is_empty());
    ensure!(reader.sync_at_or_before(video, 5000 * VIDEO_PER_MS)?.is_some_and(|sample| sample.dts == 0));
    assert_aac(&reader, TRACK_FULL, &full)?;

    use crate::cut::{cut, CutSource};

    let gap = CutSource { path: recorded.0.clone(), from_s: 2.0, to_s: Some(3.0) };
    let empty_dest = root.join("gap-only.mp4");
    ensure!(!reader.video_has_picture(2.0, 3.0)?);
    ensure!(cut(&[gap], &empty_dest, None, &mut |_| {}, &AtomicBool::new(false)).is_err());
    ensure!(!empty_dest.exists());

    // Start at the first AAC packet so this packet fixture needs no encoded silence.
    let from_s = full[0] as f64 / (1000 * AAC_PER_MS) as f64;
    let crossing = CutSource { path: recorded.0.clone(), from_s, to_s: Some(5.5) };
    let crossing_dest = root.join("through-gap.mp4");
    ensure!(reader.video_has_picture(from_s, 5.5)?);
    let output = cut(&[crossing], &crossing_dest, None, &mut |_| {}, &AtomicBool::new(false))?;
    ensure!((output.duration - (5.5 - from_s)).abs() < 1.0 / 90_000.0);
    let output = Mp4Reader::open(&crossing_dest)?;
    let video = output.video().context("Missing cut video")?;
    let (edit, _) = output.tracks[video].edit.context("Missing cut edit")?;
    let packets = output.samples(video, 0, u64::MAX)?;
    let recovery_ticks = ((5.0 - from_s) * (1000 * VIDEO_PER_MS) as f64).round() as i64;
    let resumed = packets.iter().find(|packet| packet.pts() - edit == recovery_ticks)
        .context("Recovery picture shifted in the cut")?;
    ensure!(!resumed.sync && output.read(resumed)? == picture_payload(5000, false));
    Ok(())
}

fn test_muxer(folder: PathBuf, segment_secs: u32) -> (Muxer, Receiver<RecEvent>) {
    let (events, receive) = unbounded();
    let muxer = Muxer::new(Arc::new(Shared {
        cfg: Mutex::new(RecorderConfig {
            folder,
            segment_secs,
            fps: 50,
            mic: None,
            app_slots: 1,
            record_apps: true,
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

fn picture_payload(at_ms: i64, key: bool) -> Vec<u8> {
    // Transport markers for payload checks. Decoder acceptance uses real H.264.
    let mut data = vec![0, 0, 0, 9, if key { 0x65 } else { 0x41 }];
    data.extend(at_ms.to_be_bytes());
    data
}

fn push_gop(muxer: &mut Muxer, times_ms: impl IntoIterator<Item = i64>) {
    let epoch = muxer.sh.epoch.hns;
    let packets: Vec<_> = times_ms.into_iter().enumerate().map(|(i, at_ms)| VideoPacket {
        time_hns: epoch + at_ms * HNS_PER_MS,
        data: picture_payload(at_ms, i == 0),
        key: i == 0,
        sps: (i == 0).then(|| vec![0x67, 0x64, 0, 0x1f]),
        pps: (i == 0).then(|| vec![0x68, 0xee, 0x3c, 0x80]),
        width: 16,
        height: 16,
    }).collect();
    muxer.gops.push_back(Gop { start: packets[0].time_hns, packets });
}

fn queue_audio(muxer: &mut Muxer, track: AudioTrack, positions: &[i64]) {
    let queue = muxer.audio.entry(track).or_default();
    queue.extend(positions.iter().map(|&pos| AudioPacket { track, pos, data: pos.to_be_bytes().to_vec() }));
}

fn assert_aac(reader: &Mp4Reader, track_id: u32, positions: &[i64]) -> Result<()> {
    let track = reader.track_index(track_id).context("AAC track missing")?;
    let packets = reader.samples(track, 0, 48_000 * 8)?;
    ensure!(packets.len() == positions.len(), "Track {track_id}: {} packets, expected {}", packets.len(), positions.len());
    for (packet, &pos) in packets.iter().zip(positions) {
        ensure!(packet.dts == pos as u64 && packet.duration == FRAME as u32);
        ensure!(reader.read(packet)? == pos.to_be_bytes().to_vec());
    }
    Ok(())
}

fn finish(muxer: &mut Muxer) -> Result<()> {
    let seg = muxer.seg.take().context("No current recording segment")?;
    muxer.finish_segment(seg);
    Ok(())
}

fn one_finished(events: &Receiver<RecEvent>) -> Result<(PathBuf, i64, f64)> {
    let finished: Vec<_> = events.try_iter().filter_map(|event| match event {
        RecEvent::SegmentFinished { path, start_ms, duration_s, .. } => Some((path, start_ms, duration_s)),
        _ => None,
    }).collect();
    ensure!(finished.len() == 1, "Expected one finished recording, got {finished:?}");
    Ok(finished.into_iter().next().unwrap())
}
