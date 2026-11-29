//! Seek a directly representable editor frame without building a composition.

use crate::{
    h264,
    mf::h264dec::{nv12_to_rgb, DecodedFrame, VideoDecoder},
    mp4::{reader::{Mp4Reader, Sample}, Codec},
};
use anyhow::Result;
use cv_core::editor::{AssetKind, Project, Source, Span, TICKS_PER_SECOND};
use image::{imageops, DynamicImage, Rgba, RgbaImage};

use parking_lot::{const_mutex, Mutex};
use std::{collections::VecDeque, fs::File, os::windows::io::AsRawHandle, path::Path};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
};

type FileVersion = [u32; 7];
type PictureCadence = (u64, u64);

const CADENCE_CACHE_SIZE: usize = 16;
static CADENCES: Mutex<VecDeque<(FileVersion, Option<PictureCadence>)>> = const_mutex(VecDeque::new());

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

fn inspect_cadence(reader: &Mp4Reader) -> Option<PictureCadence> {
    let (track, samples) = reader.editor_scrub_track()?;
    let step = u64::from(samples.first()?.duration);
    let timescale = u64::from(track.timescale);
    (step != 0 && timescale != 0 && has_contiguous_pictures(samples, step))
        .then_some((step, timescale))
}

fn picture_cadence(path: &Path) -> Option<PictureCadence> {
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
    let cadence = inspect_cadence(&reader);
    // Reject a file edited during the scan or replaced under the same path.
    if file_version(&file) != Some(version) || file_version(&File::open(path).ok()?) != Some(version) {
        return None;
    }
    let mut cache = CADENCES.lock();
    cache.retain(|entry| entry.0 != version);
    cache.push_front((version, cadence));
    cache.truncate(CADENCE_CACHE_SIZE);
    cadence
}

fn has_contiguous_pictures(samples: &[Sample], step: u64) -> bool {
    samples.iter().enumerate().all(|(i, sample)| {
        sample.cts == 0 && u64::from(sample.duration) == step
            && sample.dts == i as u64 * step && sample.size != 0
    })
}

pub(super) fn phase_period_frames(path: &Path, project_fps: u32) -> Option<u64> {
    let (step, timescale) = picture_cadence(path)?;
    let cadence = step.checked_mul(u64::from(project_fps)).filter(|period| *period != 0)?;
    let mut divisor = timescale;
    let mut remainder = cadence;
    while remainder != 0 {
        let next = divisor % remainder;
        divisor = remainder;
        remainder = next;
    }
    Some(cadence / divisor)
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
        if !shot.visual_transform.is_identity() {
            return Ok(None);
        }
        if let Source::Color([r, g, b]) = shot.source {
            return Ok(Some(RgbaImage::from_pixel(width, height, Rgba([r, g, b, 255]))));
        }
        let Source::Asset(id) = shot.source else { return Ok(None); };
        let Some(asset) = project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video) else {
            return Ok(None);
        };
        let reader = Mp4Reader::open(&asset.path)?;
        let time = shot.range.start + (at - start);
        return Ok(direct_frame(&reader, time, shot.range, project.canvas.fps)?
            .map(|frame| fit(&frame, width, height)));
    }
    Ok(None)
}

fn direct_frame(reader: &Mp4Reader, time: u64, range: Span, fps: u32) -> Result<Option<DecodedFrame>> {
    let Some((track, samples)) = reader.editor_scrub_track() else { return Ok(None); };
    let Some(first) = samples.first() else { return Ok(None); };
    let step = u64::from(first.duration);
    if step == 0 || step * u64::from(fps) != u64::from(track.timescale) {
        return Ok(None);
    }
    if !has_contiguous_pictures(samples, step) {
        return Ok(None);
    }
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
    let index = index as usize;
    if index >= samples.len() {
        return Ok(None);
    }
    let Codec::H264 { avcc, .. } = &track.codec else { return Ok(None); };
    let Some((length, sps, pps)) = h264::parse_avcc(avcc) else { return Ok(None); };
    let ([sps], [pps]) = (sps.as_slice(), pps.as_slice()) else { return Ok(None); };
    if h264::editor_preview_dimensions(sps) != Some((track.width, track.height)) {
        return Ok(None);
    }
    let Some(key) = samples[..=index].iter().rposition(|sample| sample.sync) else { return Ok(None); };
    let key_bytes = reader.read(&samples[key])?;
    if h264::editor_preview_packet(&key_bytes, length, sps, pps) != Some(true) {
        return Ok(None);
    }

    let mut decoder = VideoDecoder::new(avcc, None, true)?;
    let to_hns = |n| {
        ((u128::from(n) * u128::from(TICKS_PER_SECOND) + u128::from(track.timescale / 2))
            / u128::from(track.timescale)) as i64
    };
    let wanted = to_hns(samples[index].dts);
    let matching = |frame: &DecodedFrame| {
        frame.pts_hns == wanted && frame.width == track.width && frame.height == track.height
    };
    for (i, sample) in samples[key..=index].iter().enumerate() {
        let packet;
        let bytes = if i == 0 {
            &key_bytes
        } else {
            packet = reader.read(sample)?;
            if h264::editor_preview_packet(&packet, length, sps, pps).is_none() {
                return Ok(None);
            }
            &packet
        };
        let frames = decoder.decode(bytes, to_hns(sample.dts))?;
        if let Some(frame) = frames.into_iter().find(matching) {
            return Ok(Some(frame));
        }
    }
    Ok(decoder.drain()?.into_iter().find(matching))
}

fn frame_position(tick: u64, fps: u32) -> (u64, u64) {
    let ticks = u128::from(TICKS_PER_SECOND);
    let rate = u128::from(fps);
    let frame = (u128::from(tick) * rate + ticks / 2) / ticks;
    let position = (frame * ticks + rate / 2) / rate;
    (frame as u64, position as u64)
}

fn fit(frame: &DecodedFrame, width: u32, height: u32) -> RgbaImage {
    let scale = (f64::from(width) / f64::from(frame.width)).min(f64::from(height) / f64::from(frame.height));
    let w = (f64::from(frame.width) * scale).round().max(1.0) as u32;
    let h = (f64::from(frame.height) * scale).round().max(1.0) as u32;
    let image = nv12_to_rgb(frame, 0);
    let image = imageops::resize(&image, w, h, imageops::FilterType::Triangle);
    let image = DynamicImage::ImageRgb8(image).into_rgba8();
    let mut fitted = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));
    imageops::replace(&mut fitted, &image, ((width - w) / 2).into(), ((height - h) / 2).into());
    fitted
}

#[cfg(test)]
mod tests;
