//! Re-sample ambiguous native picture timestamps while retaining original audio.

use super::{cadence::step_and_tail, picture_grid::{NativeGrid, ShotGrid}, profile, scrub, RenderControl};
use crate::{
    d3d::Gpu,
    h264,
    mf::{
        h264::{EncodedFrame, EncoderChoice, EncoderConfig, RateControl, VideoEncoder},
        h264dec::{DecodedFrame, VideoDecoder},
    },
    mp4::{flat::FlatWriter, reader::{Mp4Reader, Sample}, Codec, SampleRef, TrackSpec, VideoColor},
};
use anyhow::{ensure, Context, Result};
use cv_core::editor::{Canvas, TICKS_PER_SECOND};
use std::{path::Path, sync::Arc};

pub(super) fn video(
    reader: &Mp4Reader,
    index: usize,
    packets: &[Sample],
    duplicate_order: Option<&[usize]>,
    path: &Path,
    fps: u32,
    frames: usize,
    duration: u64,
    control: &RenderControl,
) -> Result<()> {
    let track = &reader.tracks[index];
    let Codec::H264 { avcc, .. } = &track.codec else { anyhow::bail!("Expected an H.264 staging video") };
    let mut decoder = VideoDecoder::new(avcc, None, false)?;
    let canvas = Canvas { width: decoder.width, height: decoder.height, fps };
    let mut encoder = GridEncoder::new(path, canvas, frames, step_and_tail(fps, frames, duration)?, track.codec.color_for_reencode())?;
    let edit = track.edit.map_or(0, |(start, _)| start);
    let scale = i128::from(track.timescale);
    let source_time = |packet: &Sample| {
        Ok(i64::try_from(((i128::from(packet.pts()) - i128::from(edit)) * i128::from(TICKS_PER_SECOND)
            + scale / 2).div_euclid(scale))?)
    };
    let mut times = duplicate_order
        .map(|order| DuplicateTimes::new(packets, order, fps, source_time)).transpose()?;
    for (index, packet) in packets.iter().enumerate() {
        control.check()?;
        if packet.size == 0 {
            continue;
        }
        let decode_time = match &times {
            Some(times) => times.input[index],
            None => source_time(packet)?,
        };
        for mut frame in decoder.decode(&reader.read(packet)?, decode_time)? {
            if let Some(times) = &mut times { times.restore(&mut frame)?; }
            encoder.accept(frame, control)?;
        }
    }
    for mut frame in decoder.drain()? {
        if let Some(times) = &mut times { times.restore(&mut frame)?; }
        encoder.accept(frame, control)?;
    }
    if let Some(times) = times {
        ensure!(times.next == times.presentation.len(), "The decoder omitted a native picture");
    }
    encoder.finish(control)
}

/// Stage project-rate pictures at source resolution. No pixels are kept
/// between playback windows, and only one preceding GOP needs to be decoded.
pub(super) fn selected(
    path: &Path, source: &Path, grid: NativeGrid, shot: ShotGrid, frames: std::ops::Range<u64>,
    control: &RenderControl,
) -> Result<()> {
    let reader = Mp4Reader::open(source)?;
    ensure!(scrub::inspect_cadence(&reader) == Some(grid), "Source picture cadence changed");
    let (track, _) = reader.editor_scrub_track().context("Source picture layout changed")?;
    let canvas = Canvas { width: track.width, height: track.height, fps: shot.fps };
    let index_at = |frame| shot.picture_at(grid, frame);
    let first = index_at(frames.start).context("Missing first source picture")?;
    let last = index_at(frames.end - 1).context("Missing final source picture")?;
    let count = usize::try_from(frames.end - frames.start)?;
    // Supply one guard picture so Windows can trim to the planned cut
    // even when its conversion of a fractional clock rounds down.
    let mut encoder = GridEncoder::new(
        path, canvas, count + 1, (1000, 1000), track.codec.color_for_reencode(),
    )?;
    let mut next = frames.start;
    let decoded = scrub::decode_interval(&reader, grid, first, last, control, |index, picture| {
        while next < frames.end && index_at(next) == Some(index) {
            encoder.emit(&picture, control)?;
            next += 1;
        }
        if index == last { encoder.emit(&picture, control)?; }
        Ok(())
    })?;
    ensure!(decoded && next == frames.end, "The source decoder did not return the planned pictures");
    encoder.complete()
}

// Media Foundation can synthesize a later timestamp when two compressed
// pictures share a PTS. Decode with unique times in presentation order so
// both pictures keep their actual container time for grid resampling.
struct DuplicateTimes {
    input: Vec<i64>,
    presentation: Vec<i64>,
    step: i64,
    next: usize,
}

impl DuplicateTimes {
    fn new(
        packets: &[Sample], order: &[usize], fps: u32, source_time: impl Fn(&Sample) -> Result<i64>,
    ) -> Result<Self> {
        let step = TICKS_PER_SECOND.div_ceil(u64::from(fps)) as i64;
        let mut input = vec![0; packets.len()];
        let mut presentation = Vec::with_capacity(order.len());
        for &index in order {
            if packets[index].size == 0 { continue; }
            input[index] = (presentation.len() as i64).checked_mul(step).context("Decoder time is too large")?;
            presentation.push(source_time(&packets[index])?);
        }
        Ok(Self { input, presentation, step, next: 0 })
    }

    fn restore(&mut self, frame: &mut DecodedFrame) -> Result<()> {
        let pts = self.presentation.get(self.next).context("The decoder returned an extra native picture")?;
        let expected = self.next as i64 * self.step;
        ensure!(frame.pts_hns.abs_diff(expected) <= 1, "The decoder retimed a unique native picture");
        frame.pts_hns = *pts;
        self.next += 1;
        Ok(())
    }
}

struct GridEncoder<'a> {
    path: &'a Path,
    canvas: Canvas,
    total: usize,
    durations: (u32, u32),
    encoder: VideoEncoder,
    color: Option<VideoColor>,
    writer: Option<FlatWriter>,
    pending: Option<DecodedFrame>,
    next: usize,
    written: usize,
}

impl<'a> GridEncoder<'a> {
    fn new(path: &'a Path, canvas: Canvas, total: usize, durations: (u32, u32), color: Option<VideoColor>) -> Result<Self> {
        let kbps = profile(canvas)?.Video()?.Bitrate()? / 1000;
        let config = EncoderConfig {
            width: canvas.width, height: canvas.height, fps: canvas.fps,
            rate: RateControl::Cbr { kbps }, gop: canvas.fps * 2,
            choice: EncoderChoice::Auto, realtime: false,
        };
        let gpu = Gpu::primary().ok().map(Arc::new);
        let signal = color.as_ref().and_then(VideoColor::description);
        Ok(Self {
            path, canvas, total, durations,
            encoder: VideoEncoder::new_preserving_color(gpu, config, signal)?,
            color, writer: None, pending: None, next: 0, written: 0,
        })
    }

    fn time(&self, frame: usize) -> i64 {
        let fps = u128::from(self.canvas.fps);
        ((frame as u128 * u128::from(TICKS_PER_SECOND) + fps / 2) / fps) as i64
    }

    fn accept(&mut self, frame: DecodedFrame, control: &RenderControl) -> Result<()> {
        if let Some(previous) = self.pending.take() {
            ensure!(previous.pts_hns <= frame.pts_hns, "Windows decoded pictures out of presentation order");
            while self.next < self.total && self.time(self.next) < frame.pts_hns {
                self.emit(&previous, control)?;
            }
        } else {
            // If the stream opens after the initial grid point, hold its first picture.
            while self.next < self.total && self.time(self.next) < frame.pts_hns {
                self.emit(&frame, control)?;
            }
        }
        // A second picture with the same timestamp replaces the pending one
        // before any frame at that grid point is encoded.
        self.pending = Some(frame);
        Ok(())
    }

    fn emit(&mut self, frame: &DecodedFrame, control: &RenderControl) -> Result<()> {
        control.check()?;
        let time = self.time(self.next);
        let packets = self.encoder.encode_cpu(&frame.nv12, time, self.next == 0)?;
        self.next += 1;
        self.write(packets)
    }

    fn write(&mut self, packets: Vec<EncodedFrame>) -> Result<()> {
        let (step, tail) = self.durations;
        for packet in packets {
            let data = h264::annexb_to_avcc(&packet.data);
            if data.data.is_empty() {
                continue;
            }
            ensure!(self.written < self.total, "The frame-grid encoder emitted too many pictures");
            ensure!(packet.time_hns.abs_diff(self.time(self.written)) <= 1,
                "The frame-grid encoder changed the picture order");
            if self.writer.is_none() {
                let sps = data.sps.as_deref().context("The frame-grid encoder omitted its H.264 SPS")?;
                let pps = data.pps.as_deref().context("The frame-grid encoder omitted its H.264 PPS")?;
                let spec = TrackSpec {
                    id: 1, timescale: self.canvas.fps * step,
                    codec: Codec::H264 { avcc: h264::build_avcc(sps, pps), color: self.color.take() },
                    width: self.canvas.width.try_into()?, height: self.canvas.height.try_into()?,
                    name: "Video".into(), enabled: true, default_duration: step,
                };
                self.writer = Some(FlatWriter::new(self.path, &[spec], 0)?);
            }
            let duration = if self.written + 1 == self.total { tail } else { step };
            self.writer.as_mut().context("Missing frame-grid MP4 writer")?
                .add(0, &SampleRef { data: &data.data, duration, sync: packet.key || data.idr, cts: 0 })?;
            self.written += 1;
        }
        Ok(())
    }

    fn finish(mut self, control: &RenderControl) -> Result<()> {
        let last = self.pending.take().context("Windows returned no pictures to put on the frame grid")?;
        while self.next < self.total {
            self.emit(&last, control)?;
        }
        self.complete()
    }

    fn complete(mut self) -> Result<()> {
        let packets = self.encoder.finish()?;
        self.write(packets)?;
        ensure!(self.written == self.total, "The frame-grid encoder omitted pictures");
        self.writer.take().context("Missing frame-grid MP4 writer")?.finish(self.path, None)?;
        Ok(())
    }
}
