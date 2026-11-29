use super::*;
use crate::editor::Apartment;
use std::{fs, path::PathBuf};

fn review_root() -> Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.clipvault-local/qa/editor-reviews");
    Ok(root.canonicalize()?)
}

#[test]
#[ignore = "requires the in-project first-time reviewer’s 25 fps export"]
fn changes_only_the_video_timing_table_on_a_half_frame_trim() -> Result<()> {
    let root = review_root()?;
    let original = root.join("client-review-979afd4c/output/Client screening.mp4");
    let before = fs::read(&original)?;
    let work = tempfile::Builder::new().prefix("editor-grid-table-").tempdir_in(&root)?;
    let staged = work.path().join("staged.mp4");
    fs::copy(&original, &staged)?;
    let native = Mp4Reader::open(&staged)?;
    let video = native.video().context("Reviewer fixture has no video")?;
    let (offset, table) = native.video_decode_timing_table(native.tracks[video].id)?
        .context("Reviewer fixture has no video timing table")?;
    drop(native);
    let remuxed = work.path().join("remuxed.mp4");
    let control = RenderControl::default();
    assert!(!normalize(&staged, &remuxed, 25, 145 * TICKS_PER_SECOND / 10, &control)?);
    assert!(!remuxed.exists());

    let after = fs::read(&staged)?;
    let offset = offset as usize;
    let end = offset + table.len();
    assert_eq!(before.len(), after.len());
    assert_eq!(before[..offset], after[..offset]);
    assert_eq!(before[end..], after[end..]);
    assert_ne!(before[offset..end], after[offset..end]);

    // A regular native frame grid bypasses both the in-place patch and remux.
    assert!(!normalize(&staged, &remuxed, 25, 145 * TICKS_PER_SECOND / 10, &control)?);
    assert_eq!(fs::read(&staged)?, after);
    assert_eq!(fs::read(&original)?, before);
    Ok(())
}

#[test]
#[ignore = "requires the in-project first-time reviewer’s duplicate-frame portrait export"]
fn copies_original_aac_samples_and_timestamps_when_reframing_is_necessary() -> Result<()> {
    let root = review_root()?;
    let _apartment = Apartment::enter()?;
    let original = root.join("portrait-review-43b8c4bc/output/courtside-replay.mp4");
    let before = fs::read(&original)?;
    let work = tempfile::Builder::new().prefix("editor-grid-aac-").tempdir_in(&root)?;
    let staged = work.path().join("staged.mp4");
    fs::copy(&original, &staged)?;
    let remuxed = work.path().join("reframed.mp4");
    assert!(normalize(&staged, &remuxed, 30, 15 * TICKS_PER_SECOND, &RenderControl::default())?);
    let native = Mp4Reader::open(&staged)?;
    let fixed = Mp4Reader::open(&remuxed)?;
    let first = native.audio()[0];
    let second = fixed.audio()[0];
    assert_eq!(native.tracks[first].timescale, fixed.tracks[second].timescale);
    let originals = native.samples(first, 0, u64::MAX)?;
    let copies = fixed.samples(second, 0, u64::MAX)?;
    assert_eq!(originals.len(), copies.len());
    for (old, new) in originals.iter().zip(&copies) {
        assert_eq!((old.dts, old.duration, old.cts), (new.dts, new.duration, new.cts));
        assert_eq!(native.read(old)?, fixed.read(new)?);
    }
    assert_eq!(fs::read(&staged)?, before);
    assert_eq!(fs::read(&original)?, before);
    eprintln!("Preserved {} original AAC packets with their exact decode times and durations", copies.len());
    Ok(())
}


fn packet_fixture(path: &Path, video: &[(u32, i32)], timing: Option<TrackTiming>) -> Result<()> {
    use crate::mp4::{Buf, Codec};

    let specs = [
        TrackSpec {
            id: 1, timescale: 24_000, codec: Codec::H264 { avcc: vec![1, 66, 0, 31, 255], color: None },
            width: 320, height: 180, name: "Picture".into(), enabled: true, default_duration: 1000,
        },
        TrackSpec {
            id: 2, timescale: 48_000,
            codec: Codec::Aac { asc: vec![0x11, 0x90], channels: 2, sample_rate: 48_000, avg_bitrate: 0 },
            width: 0, height: 0, name: "Sound".into(), enabled: true, default_duration: 1024,
        },
    ];
    let mut writer = FlatWriter::new(path, &specs, 0)?;
    writer.set_movie_timescale(48_000);
    if let Some(timing) = timing {
        writer.set_track_timing(0, timing);
    }
    for (i, &(duration, cts)) in video.iter().enumerate() {
        writer.add(0, &SampleRef {
            data: &(i as u32).to_be_bytes(), duration, cts, sync: i == 0,
        })?;
    }
    for i in 0..12 {
        writer.add(1, &SampleRef {
            data: &[i], duration: 1024, cts: 0, sync: true,
        })?;
    }
    let mut edit = Buf::default();
    let list = edit.begin_full(b"elst", 1, 0);
    edit.u32(2);
    edit.u64(37);
    edit.u64(u64::MAX); // An empty leading edit.
    edit.u32(0x0001_0000);
    edit.u64(9_601);
    edit.u64(512); // AAC priming offset.
    edit.u32(0x0001_0000);
    edit.end(list);
    writer.set_track_timing(1, TrackTiming {
        movie_duration: 9_638,
        media_duration: 12 * 1024,
        edit: Some(edit.0),
    });
    writer.finish(path, None)?;
    Ok(())
}

fn assert_audio_unchanged(before: &Mp4Reader, after: &Mp4Reader) -> Result<()> {
    let first = before.audio()[0];
    let second = after.audio()[0];
    assert_eq!(before.tracks[first], after.tracks[second]);
    let (before_scale, before_timing) = presentation::read_track_timings(before, &[before.tracks[first].id])?;
    let (after_scale, after_timing) = presentation::read_track_timings(after, &[after.tracks[second].id])?;
    assert_eq!(before_scale, after_scale);
    assert_eq!(before_timing[0].edit, after_timing[0].edit);
    let original_packets = before.samples(first, 0, u64::MAX)?;
    let corrected_packets = after.samples(second, 0, u64::MAX)?;
    assert_eq!(original_packets.len(), corrected_packets.len());
    for (original, corrected) in original_packets.iter().zip(&corrected_packets) {
        assert_eq!((original.dts, original.duration, original.cts), (corrected.dts, corrected.duration, corrected.cts));
        assert_eq!(before.read(original)?, after.read(corrected)?);
    }
    Ok(())
}

#[test]
fn repairs_one_tick_at_an_exact_24_fps_cut_without_remuxing() -> Result<()> {
    let work = tempfile::tempdir()?;
    let source = work.path().join("native.mp4");
    let staged = work.path().join("staged.mp4");
    let remuxed = work.path().join("remuxed.mp4");
    let duration = 9 * TICKS_PER_SECOND;
    let mut video = vec![(1000, 0); 216];
    video[113].0 = 999;
    // Native output has one short STTS entry and a media header that is
    // another tick shorter than the sum of its sample table.
    packet_fixture(&source, &video, Some(TrackTiming {
        movie_duration: 431_997,
        media_duration: 215_998,
        edit: None,
    }))?;
    fs::copy(&source, &staged)?;
    let original = Mp4Reader::open(&source)?;
    let track = original.video().unwrap();
    let samples = original.samples(track, 0, u64::MAX)?;
    assert_eq!(samples[114].pts(), 113_999);
    assert_eq!(samples[215].end(), 215_999);
    assert_eq!(original.tracks[track].header_duration, 215_998);
    assert_eq!(original.declared_track_end(track), (431_997, 48_000));

    assert!(!normalize(&staged, &remuxed, 24, duration, &RenderControl::default())?);
    assert!(!remuxed.exists());
    let fixed = Mp4Reader::open(&staged)?;
    let fixed_track = fixed.video().unwrap();
    let fixed_samples = fixed.samples(fixed_track, 0, u64::MAX)?;
    assert_eq!(fixed.tracks[fixed_track].header_duration, 216_000);
    assert_eq!(fixed.declared_track_end(fixed_track), (432_000, 48_000));
    assert_eq!(fixed_samples.len(), 216);
    for (i, packet) in fixed_samples.iter().enumerate() {
        assert_eq!((packet.pts(), packet.duration), (i as i64 * 1000, 1000));
        assert_eq!(packet.offset, samples[i].offset);
        assert_eq!(fixed.read(packet)?, original.read(&samples[i])?);
    }
    assert_audio_unchanged(&original, &fixed)?;
    let corrected = fs::read(&staged)?;
    assert!(!normalize(&staged, &remuxed, 24, duration, &RenderControl::default())?);
    assert_eq!(fs::read(&staged)?, corrected);
    assert!(!remuxed.exists());
    Ok(())
}

#[test]
fn preserves_reordered_packets_and_exact_fractional_picture_end() -> Result<()> {
    let work = tempfile::tempdir()?;
    let staged = work.path().join("reordered.mp4");
    let remuxed = work.path().join("fractional.mp4");
    // Decode order is first picture, last picture, then the intervening B picture.
    packet_fixture(&staged, &[(999, 0), (1000, 1000), (1000, -999)], None)?;
    // Two full 24 fps periods followed by a fractional last frame. The extra
    // project tick requires a clock more precise than the native 24 kHz clock.
    let duration = TICKS_PER_SECOND / 10 + 1;
    let original = Mp4Reader::open(&staged)?;
    assert!(normalize(&staged, &remuxed, 24, duration, &RenderControl::default())?);
    let fixed = Mp4Reader::open(&remuxed)?;
    let fixed_track = fixed.video().unwrap();
    let scale = u64::from(fixed.tracks[fixed_track].timescale);
    let fixed_samples = fixed.samples(fixed_track, 0, u64::MAX)?;
    assert_eq!(fixed_samples.len(), 3);
    for (i, rank) in [0, 2, 1].into_iter().enumerate() {
        let packet = fixed_samples[i];
        let bytes = u32::from_be_bytes(fixed.read(&packet)?.try_into().unwrap());
        assert_eq!(bytes as usize, i);
        assert_eq!(packet.pts() as u64 * 24, rank * scale);
        if rank == 2 {
            assert_eq!((packet.pts() as u64 + u64::from(packet.duration)) * TICKS_PER_SECOND, duration * scale);
        } else {
            assert_eq!(u64::from(packet.duration) * 24, scale);
        }
    }
    assert_eq!(fixed.end_ticks(fixed_track) * TICKS_PER_SECOND, duration * scale);
    assert_eq!(fixed.tracks[fixed_track].header_duration, fixed.end_ticks(fixed_track));
    assert_audio_unchanged(&original, &fixed)?;
    Ok(())
}

#[test]
fn rounded_exclusive_end_does_not_add_a_second_picture() -> Result<()> {
    let work = tempfile::tempdir()?;
    let staged = work.path().join("rounded-end.mp4");
    let remuxed = work.path().join("rounded-end-repaired.mp4");
    packet_fixture(&staged, &[(1000, 0)], None)?;
    let duration = cv_core::editor::frame_tick(1, 24);
    assert!(normalize(&staged, &remuxed, 24, duration, &RenderControl::default())?);
    let reader = Mp4Reader::open(&remuxed)?;
    let video = reader.video().unwrap();
    let packets = reader.samples(video, 0, u64::MAX)?;
    assert_eq!(packets.len(), 1);
    assert_eq!(u64::from(packets[0].duration) * TICKS_PER_SECOND,
        duration * u64::from(reader.tracks[video].timescale));
    Ok(())
}
