//! Decode an unambiguous, directly representable source picture.

use super::{picture_grid::NativeGrid, ConformedWindow, RenderControl};

use crate::{
    h264,
    mf::h264dec::{nv12_to_rgb, DecodedFrame, VideoDecoder},
    mp4::{reader::{Mp4Reader, Sample}, Codec},
};
use anyhow::{Context, Result};
use cv_core::editor::{frame_number, frame_tick, AssetKind, Canvas, Project, Source, Span, TICKS_PER_SECOND, VisualTransform};
use image::{DynamicImage, Rgba, RgbaImage};

use parking_lot::{const_mutex, Mutex};
use std::{
    collections::{HashMap, VecDeque}, fs::File, os::windows::io::AsRawHandle, path::Path,
};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
};

type FileVersion = [u32; 7];

const CADENCE_CACHE_SIZE: usize = 16;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CadenceRecord {
    Conforming(NativeGrid),
    Native { grid: Option<NativeGrid>, flat_avc: bool },
}

static CADENCES: Mutex<VecDeque<(FileVersion, Option<CadenceRecord>)>> = const_mutex(VecDeque::new());

fn file_version(file: &File) -> Option<FileVersion> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The owned File keeps its handle valid for the call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).ok()? };
    Some([
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow,
        info.nFileSizeHigh, info.nFileSizeLow,
        info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime,
    ])
}

pub(super) fn inspect_cadence(reader: &Mp4Reader) -> Option<NativeGrid> {
    let (track, samples) = reader.editor_scrub_track()?;
    let step = u64::from(samples.first()?.duration);
    let timescale = u64::from(track.timescale);
    (step != 0 && timescale != 0 && has_contiguous_pictures(samples, step))
        .then_some(NativeGrid { step, scale: timescale, count: samples.len() })
}

fn picture_cadence(path: &Path) -> Option<CadenceRecord> {
    let file = File::open(path).ok()?;
    let version = file_version(&file)?;
    {
        let mut cache = CADENCES.lock();
        if let Some(index) = cache.iter().position(|entry| entry.0 == version) {
            let entry = cache.remove(index)?;
            cache.push_front(entry);
            return entry.1;
        }
    }

    let reader = Mp4Reader::open_file(path, file.try_clone().ok()?).ok()?;
    let cadence = Some(cadence_record(&reader, inspect_cadence(&reader)));
    if !cadence_is_current(path, &file, version) {
        return None;
    }
    remember_cadence(version, cadence);
    cadence
}

fn cadence_record(reader: &Mp4Reader, grid: Option<NativeGrid>) -> CadenceRecord {
    if let Some(grid) = grid {
        if reader.editor_scrub_track().is_some_and(|(track, _)| decoder_config(track).is_some()) {
            return CadenceRecord::Conforming(grid);
        }
    }
    let flat_avc = !reader.is_fragmented() && reader.video()
        .is_some_and(|index| matches!(&reader.tracks[index].codec, Codec::H264 { .. }));
    CadenceRecord::Native { grid, flat_avc }
}

fn cadence_is_current(path: &Path, file: &File, version: FileVersion) -> bool {
    // Check both edits to the opened file and replacement of the named path.
    file_version(file) == Some(version)
        && File::open(path).ok().and_then(|file| file_version(&file)) == Some(version)
}

fn remember_cadence(version: FileVersion, cadence: Option<CadenceRecord>) {
    let mut cache = CADENCES.lock();
    cache.retain(|entry| entry.0 != version);
    cache.push_front((version, cadence));
    cache.truncate(CADENCE_CACHE_SIZE);
}

fn has_contiguous_pictures(samples: &[Sample], step: u64) -> bool {
    samples.iter().enumerate().all(|(i, sample)| {
        sample.cts == 0 && u64::from(sample.duration) == step
            && sample.dts == i as u64 * step && sample.size != 0
    })
}

/// One operation's cadence results, including unsupported or unavailable paths.
/// Exact paths avoid filesystem work to resolve aliases. Every new operation
/// starts empty and uses the version-checked shared cache on its first lookup.
#[derive(Default)]
pub(super) struct CadenceProbes<'a> {
    by_path: HashMap<&'a Path, Option<CadenceRecord>>,
}

impl<'a> CadenceProbes<'a> {
    fn get_or_probe(
        &mut self, path: &'a Path, probe: impl FnOnce(&Path) -> Option<CadenceRecord>,
    ) -> Option<CadenceRecord> {
        *self.by_path.entry(path).or_insert_with(|| probe(path))
    }

    pub(super) fn cadence(&mut self, path: &'a Path) -> Option<CadenceRecord> {
        self.get_or_probe(path, picture_cadence)
    }

    pub(super) fn phase_period_frames(&mut self, path: &'a Path, project_fps: u32) -> Option<u64> {
        let NativeGrid { step, scale, .. } = match self.cadence(path)? {
            CadenceRecord::Conforming(grid) => grid,
            CadenceRecord::Native { grid, .. } => grid?,
        };
        let cadence = step.checked_mul(u64::from(project_fps)).filter(|period| *period != 0)?;
        let mut divisor = scale;
        let mut remainder = cadence;
        while remainder != 0 {
            let next = divisor % remainder;
            divisor = remainder;
            remainder = next;
        }
        Some(cadence / divisor)
    }
}

pub(super) fn picture(project: &Project, at: u64, width: u32, height: u32) -> Result<Option<RgbaImage>> {
    let ratio_error = (u64::from(width) * u64::from(project.canvas.height))
        .abs_diff(u64::from(height) * u64::from(project.canvas.width));
    if ratio_error > u64::from(project.canvas.width.max(project.canvas.height)) {
        return Ok(None);
    }

    let mut start = 0;
    for shot in &project.shots {
        let end = start + shot.range.len();
        if at >= end {
            start = end;
            continue;
        }
        if let Source::Color([r, g, b]) = shot.source {
            return Ok(Some(RgbaImage::from_pixel(width, height, Rgba([r, g, b, 255]))));
        }
        let Source::Asset(id) = shot.source else { return Ok(None); };
        let Some(asset) = project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video) else {
            return Ok(None);
        };
        let fps = project.canvas.fps;
        let frame = frame_number(at, fps);
        let time = shot.range.start + (at - start);
        let file = File::open(&asset.path).with_context(|| format!("opening {}", asset.path.display()))?;
        let version = file_version(&file);
        let reader = Mp4Reader::open_file(&asset.path, file.try_clone()?)?;
        let Some(grid) = inspect_cadence(&reader) else { return Ok(None); };
        let mut cadences = CadenceProbes::default();
        if let Some(version) = version {
            let cadence = cadence_record(&reader, Some(grid));
            if !cadence_is_current(&asset.path, &file, version) { return Ok(None); }
            // The direct reader has already parsed this source for the same request.
            remember_cadence(version, Some(cadence));
            cadences.by_path.insert(&asset.path, Some(cadence));
        }
        drop(file);
        let conformed = ConformedWindow::plan(project, 0, &mut cadences);
        let planned = conformed.as_ref().and_then(|plan| plan.picture_shots.get(&shot.id));
        let direct = if let Some((planned_grid, mapping)) = planned {
            if frame_tick(frame, fps) != at { return Ok(None); }
            if *planned_grid != grid { return Ok(None); }
            let Some(index) = mapping.picture_at(grid, frame) else { return Ok(None); };
            read_frame(&reader, grid, index)?
        } else if shot.visual_transform.is_identity() && grid.step * u64::from(fps) == grid.scale {
            direct_frame(&reader, grid, time, shot.range, fps)?
        } else {
            return Ok(None);
        };
        return Ok(direct.map(|frame| fit(&frame, Canvas { width, height, fps }, shot.visual_transform)));
    }
    Ok(None)
}

fn direct_frame(reader: &Mp4Reader, grid: NativeGrid, time: u64, range: Span, fps: u32) -> Result<Option<DecodedFrame>> {
    let (_, source_in) = frame_position(range.start, fps);
    let (index, source_time) = frame_position(time, fps);
    // A subtraction and addition of rounded timeline ticks can move a
    // fractional-rate grid position by one tick (100 ns).
    let rounding = u64::from(TICKS_PER_SECOND % u64::from(fps) != 0);
    if range.start != source_in || time.abs_diff(source_time) > rounding
        || source_time < range.start || source_time >= range.end
    {
        return Ok(None);
    }
    read_frame(reader, grid, index as usize)
}

fn decoder_config(track: &crate::mp4::reader::TrackInfo) -> Option<(usize, Vec<u8>, Vec<u8>)> {
    let Codec::H264 { avcc, .. } = &track.codec else { return None; };
    let (length, mut sps, mut pps) = h264::parse_avcc(avcc)?;
    if sps.len() != 1 || pps.len() != 1
        || h264::editor_preview_dimensions(&sps[0]) != Some((track.width, track.height))
    {
        return None;
    }
    Some((length, sps.pop()?, pps.pop()?))
}

fn read_frame(reader: &Mp4Reader, grid: NativeGrid, index: usize) -> Result<Option<DecodedFrame>> {
    let mut target = None;
    let decoded = decode_interval(reader, grid, index, index, &RenderControl::default(), |i, frame| {
        if i == index { target = Some(frame); }
        Ok(())
    })?;
    Ok(target.filter(|_| decoded))
}

/// Decode from the preceding IDR through the last requested picture. The
/// visitor sees each picture once; it controls which pictures to emit.
pub(super) fn decode_interval(
    reader: &Mp4Reader, grid: NativeGrid, first: usize, last: usize, control: &RenderControl,
    mut receive: impl FnMut(usize, DecodedFrame) -> Result<()>,
) -> Result<bool> {
    let Some((track, samples)) = reader.editor_scrub_track() else { return Ok(false); };
    let Some(prefix) = samples.get(..=first) else { return Ok(false); };
    let Some(key) = prefix.iter().rposition(|sample| sample.sync) else { return Ok(false); };
    let Some(packets) = samples.get(key..=last) else { return Ok(false); };
    let Some((length, sps, pps)) = decoder_config(track) else { return Ok(false); };
    let Codec::H264 { avcc, .. } = &track.codec else { return Ok(false); };
    let mut decoder = VideoDecoder::new(avcc, None, true)?;
    let mut next = key;
    let mut accept = |frame: DecodedFrame| -> Result<bool> {
        if frame.pts_hns != grid.tick(next) as i64
            || frame.width != track.width || frame.height != track.height
        {
            return Ok(false);
        }
        if next >= first { receive(next, frame)?; }
        next += 1;
        Ok(true)
    };
    for (index, sample) in (key..).zip(packets) {
        control.check()?;
        let bytes = reader.read(sample)?;
        let idr = h264::editor_preview_packet(&bytes, length, &sps, &pps);
        if idr.is_none() || (index == key && idr != Some(true)) { return Ok(false); }
        for frame in decoder.decode(&bytes, grid.tick(index) as i64)? {
            if !accept(frame)? { return Ok(false); }
        }
    }
    for frame in decoder.drain()? {
        if !accept(frame)? { return Ok(false); }
    }
    Ok(next == last + 1)
}

fn frame_position(tick: u64, fps: u32) -> (u64, u64) {
    let ticks = u128::from(TICKS_PER_SECOND);
    let rate = u128::from(fps);
    let frame = (u128::from(tick) * rate + ticks / 2) / ticks;
    let position = (frame * ticks + rate / 2) / rate;
    (frame as u64, position as u64)
}

fn fit(frame: &DecodedFrame, canvas: Canvas, transform: VisualTransform) -> RgbaImage {
    let image = DynamicImage::ImageRgb8(nv12_to_rgb(frame, 0)).into_rgba8();
    super::stills::frame(image, canvas, transform)
}

#[cfg(test)]
mod tests;
