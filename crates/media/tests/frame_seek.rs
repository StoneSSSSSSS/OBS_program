use anyhow::{ensure, Context, Result};
use cv_media::{
    h264::{annexb_to_avcc, build_avcc},
    mf::h264::{EncoderChoice, EncoderConfig, RateControl, VideoEncoder},
    mp4::{flat::FlatWriter, reader::Mp4Reader, Codec, SampleRef, TrackSpec},
    thumb::frame_at_time,
};

#[test]
fn inspects_both_sides_of_a_short_sample_before_a_keyframe() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("seek.mp4");
    let (width, height, fps) = (160, 96, 24);
    let area = (width * height) as usize;
    let mut encoder = VideoEncoder::new(None, EncoderConfig {
        width, height, fps, gop: fps,
        rate: RateControl::Cbr { kbps: 700 }, choice: EncoderChoice::Software, realtime: false,
    })?;
    let mut packets = Vec::new();
    for i in 0..2 * fps {
        let mut pixels = vec![128; area * 3 / 2];
        pixels[..area].fill(if i < fps { 40 } else { 200 });
        packets.extend(encoder.encode_cpu(&pixels, i64::from(i) * 10_000_000 / i64::from(fps), i % fps == 0)?);
    }
    packets.extend(encoder.finish()?);
    assert_eq!(packets.len(), (2 * fps) as usize);

    let first = annexb_to_avcc(&packets[0].data);
    let avcc = build_avcc(first.sps.as_deref().context("No SPS")?, first.pps.as_deref().context("No PPS")?);
    let timescale = 24_000;
    let mut writer = FlatWriter::new(&path, &[TrackSpec {
        id: 1, timescale, codec: Codec::h264_bt709(avcc),
        width: width as u16, height: height as u16, name: "Video".into(),
        enabled: true, default_duration: 1000,
    }], 0)?;
    for (i, packet) in packets.into_iter().enumerate() {
        let sample = annexb_to_avcc(&packet.data);
        let data = [vec![0, 0, 0, 2, 9, 0xf0], sample.data].concat();
        writer.add(0, &SampleRef {
            data: &data, duration: if i == 23 { 999 } else { 1000 }, sync: sample.idr, cts: 0,
        })?;
    }
    writer.finish(&path, None)?;
    let reader = Mp4Reader::open(&path)?;
    let video = reader.video().context("No video")?;
    let mut failures = Vec::new();
    for (at, expected, bright) in [
        (0.0, 0, false),
        (23_998.75, 23_000, false),
        (23_999.0, 23_999, true),
        (24_000.0, 23_999, true),
        (24_998.75, 23_999, true),
        (24_999.0, 24_999, true),
        (47_998.75, 46_999, true),
    ] {
        let seconds = at / f64::from(timescale);
        match frame_at_time(&reader, video, seconds) {
            Ok((frame, presented)) => {
                let actual = (presented * f64::from(timescale)).round() as i64;
                if actual != expected || (frame.nv12[area / 2 + 8] > 120) != bright {
                    failures.push(format!("{at} ticks: got {actual} for {expected}, luma {}", frame.nv12[area / 2 + 8]));
                }
            }
            Err(error) => failures.push(format!("{at} ticks: {error}")),
        }
    }
    ensure!(failures.is_empty(), "{failures:?}");
    Ok(())
}
