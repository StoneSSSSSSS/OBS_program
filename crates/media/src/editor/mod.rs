//! WinRT composition for the multi-clip editor.

mod cadence;
mod captions;
mod color;
mod fades;
mod picture_grid;
mod reframe;
mod scrub;
#[cfg(test)]
mod presentation_tests;
mod stills;
mod title;
mod visual_transforms;

pub mod waveform;

use anyhow::{bail, ensure, Context, Result};
use cv_core::editor::{frame_tick, AssetInfo, AssetKind, Canvas, Project, Source, Span, TICKS_PER_SECOND};
use picture_grid::{first_frame, NativeGrid, ShotGrid};
use scrub::{CadenceProbes, CadenceRecord};
use image::RgbaImage;
use std::{
    collections::HashMap, fmt, fs,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use windows::{
    core::{HSTRING, PCWSTR},
    Foundation::{AsyncOperationProgressHandler, AsyncStatus, TimeSpan},
    Graphics::Imaging::ImageStream,
    Media::{
        Editing::{
            BackgroundAudioTrack, MediaClip, MediaComposition, MediaTrimmingPreference,
            VideoFramePrecision,
        },
        MediaProperties::{
            MediaEncodingProfile,
            VideoEncodingQuality,
        },
        Transcoding::TranscodeFailureReason,
    },
    Storage::{Streams::DataReader, StorageFile},
    Win32::{
        Media::MediaFoundation::{MFVideoTransferMatrix_BT601, MF_MT_YUV_MATRIX},
        Storage::FileSystem::MoveFileW,
        System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    },
};

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self> {
        // Call on an editor worker so blocking WinRT operations have an MTA.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.context("Initialize Windows media")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn ticks(value: u64) -> Result<TimeSpan> {
    Ok(TimeSpan { Duration: value.try_into().context("Media timestamp exceeds Windows range")? })
}

fn positive_ticks(value: TimeSpan) -> Result<u64> {
    ensure!(value.Duration > 0, "Media has no playable duration");
    Ok(value.Duration as u64)
}

fn media_path(path: &Path) -> Result<HSTRING> {
    let absolute = std::path::absolute(path)?;
    // WinRT expects DOS/UNC path spelling even when the caller used a
    // canonical Windows extended-length path.
    let wide = absolute.as_os_str().encode_wide().collect::<Vec<_>>();
    let verbatim_unc = r"\\?\UNC\".encode_utf16().collect::<Vec<_>>();
    let verbatim_disk = r"\\?\".encode_utf16().collect::<Vec<_>>();
    let path = if let Some(unc) = wide.strip_prefix(verbatim_unc.as_slice()) {
        HSTRING::from_wide(&r"\\".encode_utf16().chain(unc.iter().copied()).collect::<Vec<_>>())?
    } else {
        HSTRING::from_wide(wide.strip_prefix(verbatim_disk.as_slice()).unwrap_or(&wide))?
    };
    Ok(path)
}

fn storage_file(path: &Path) -> Result<StorageFile> {
    StorageFile::GetFileFromPathAsync(&media_path(path)?)?
        .get()
        .with_context(|| format!("Open {}", path.display()))
}

fn picture_duration(reader: &crate::mp4::reader::Mp4Reader) -> Option<u64> {
    let (ticks, scale) = reader.picture_duration()?;
    let scale = u128::from(scale);
    let duration = (u128::from(ticks) * u128::from(TICKS_PER_SECOND) + scale / 2) / scale;
    u64::try_from(duration).ok().filter(|duration| (1..=i64::MAX as u64).contains(duration))
}

fn video_info(clip: &MediaClip, path: &Path) -> Result<AssetInfo> {
    let native_duration = positive_ticks(clip.OriginalDuration()?)?;
    let duration = crate::mp4::reader::Mp4Reader::open(path).ok()
        .and_then(|reader| picture_duration(&reader)).unwrap_or(native_duration).min(native_duration);
    let props = clip.GetVideoEncodingProperties()?;
    let (width, height) = (props.Width()?, props.Height()?);
    ensure!(width > 0 && height > 0, "Media has no video picture");
    Ok(AssetInfo {
        kind: AssetKind::Video,
        fps_milli: props.FrameRate().ok().and_then(|rate| {
            let n = u64::from(rate.Numerator().ok()?);
            let d = u64::from(rate.Denominator().ok()?);
            u32::try_from((n * 1000 + d / 2).checked_div(d)?).ok().filter(|rate| *rate > 0)
        }),
        duration,
        width,
        height,
    })
}

fn audio_info(file: &StorageFile) -> Result<AssetInfo> {
    let track = BackgroundAudioTrack::CreateFromFileAsync(file)?.get()?;
    Ok(AssetInfo {
        kind: AssetKind::Audio,
        fps_milli: None,
        duration: positive_ticks(track.OriginalDuration()?)?,
        width: 0,
        height: 0,
    })
}

/// Opens an input with the same Windows media APIs used to render it.
pub fn probe(path: &Path) -> Result<AssetInfo> {
    let _apartment = Apartment::enter()?;
    let file = storage_file(path)?;
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
    let result = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "tiff" | "tif" | "webp" | "heic" | "heif" => {
            stills::probe(&file)
        }
        "wav" | "mp3" | "flac" | "m4a" | "aac" | "wma" | "aiff" | "aif" | "opus" | "ogg" => audio_info(&file),
        _ => MediaClip::CreateFromFileAsync(&file)
            .and_then(|operation| operation.get())
            .map_err(anyhow::Error::from)
            .and_then(|clip| video_info(&clip, path))
            .or_else(|video_error| {
                if let Ok(reader) = crate::mp4::reader::Mp4Reader::open(path) {
                    let info = crate::probe::probe_reader(&reader);
                    if info.fragmented && info.video_codec == "h264" && info.duration > 0.0 {
                        return Ok(AssetInfo {
                            kind: AssetKind::Video,
                            fps_milli: (info.fps > 0.0).then(|| (info.fps * 1000.0).round() as u32),
                            duration: picture_duration(&reader)
                                .unwrap_or_else(|| (info.duration * TICKS_PER_SECOND as f64).round() as u64),
                            width: info.width,
                            height: info.height,
                        });
                    }
                }
                audio_info(&file).with_context(|| format!("Video import also failed: {video_error:#}"))
            }),
    };
    result.with_context(|| format!("Cannot import {}", path.display()))
}

/// Decodes a small source picture in memory for the replacement prompt.
/// Call on a media worker. Composed timeline previews use a separate entry point.
pub fn source_thumbnail(path: &Path, info: AssetInfo, max_edge: u32) -> Result<RgbaImage> {
    ensure!(info.kind != AssetKind::Audio, "Audio has no source picture");
    ensure!((1..=512).contains(&max_edge), "Invalid source picture size");
    let _apartment = Apartment::enter()?;
    let file = storage_file(path)?;
    if info.kind == AssetKind::Image {
        return stills::thumbnail(&file, max_edge);
    }

    let (width, height) = thumbnail_dimensions(info.width, info.height, max_edge)?;
    let clip = MediaClip::CreateFromFileAsync(&file)?.get()?;
    let duration = positive_ticks(clip.OriginalDuration()?)?.min(info.duration);
    // Sample near the opening without walking the entire clip or sampling its end.
    let at = (duration / 2).min(TICKS_PER_SECOND / 2);
    let composition = MediaComposition::new()?;
    composition.Clips()?.Append(&clip)?;
    let thumbnail = composition.GetThumbnailAsync(
        ticks(at)?, width as i32, height as i32, VideoFramePrecision::NearestFrame,
    )?.get()?;
    ensure!(thumbnail.Size()? <= 4 * 1024 * 1024, "The replacement picture is too large");
    let image = read_thumbnail(&thumbnail)?;
    ensure!(image.width() <= max_edge && image.height() <= max_edge, "Invalid source picture dimensions");
    Ok(image)
}

fn thumbnail_dimensions(width: u32, height: u32, max_edge: u32) -> Result<(u32, u32)> {
    ensure!(width > 0 && height > 0, "The source has no picture dimensions");
    let largest = u64::from(width.max(height));
    let edge = u64::from(max_edge).min(largest);
    let scale = |size| ((u64::from(size) * edge + largest / 2) / largest).max(1) as u32;
    Ok((scale(width), scale(height)))
}

/// The renderer stopped before publishing in response to a cancellation request.
#[derive(Debug)]
pub struct RenderCancelled;

impl fmt::Display for RenderCancelled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Editor export cancelled")
    }
}

impl std::error::Error for RenderCancelled {}

/// Cancellation and normalized progress for one render.
#[derive(Default)]
pub struct RenderControl {
    cancelled: AtomicBool,
    commit: Mutex<()>,
    progress: Arc<AtomicU32>,
}

impl RenderControl {
    pub fn cancel(&self) {
        let _commit = self.commit();
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn progress(&self) -> f32 {
        f32::from_bits(self.progress.load(Ordering::Relaxed))
    }

    fn commit(&self) -> MutexGuard<'_, ()> {
        self.commit.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(RenderCancelled.into());
        }
        Ok(())
    }
}

fn trim_duration(original: TimeSpan, range: Span) -> Result<TimeSpan> {
    let duration = positive_ticks(original)?;
    ensure!(range.start < range.end && range.end <= duration, "Source trim exceeds the available media");
    ticks(duration - range.end)
}

fn select_full_mix(clip: &MediaClip, path: &Path) -> Result<()> {
    // Native ClipVault files place the full mix before the microphone and app tracks.
    // Use the stored role to choose it when present, and preserve Windows' default
    // selection for other files.
    if let Ok(info) = crate::probe::probe(path) {
        if let Some(track) = info.audio.iter().find(|track| track.role == crate::probe::TrackRole::Full) {
            ensure!(track.index < clip.EmbeddedAudioTracks()?.Size()? as usize, "ClipVault full mix is missing");
            clip.SetSelectedEmbeddedAudioTrackIndex(track.index as u32)?;
        }
    }
    Ok(())
}

fn open_video(path: &Path, range: Span, work: &Path, id: u64, control: &RenderControl) -> Result<(MediaClip, Span, StorageFile)> {
    let file = storage_file(path)?;
    match MediaClip::CreateFromFileAsync(&file).and_then(|operation| operation.get()) {
        Ok(clip) => {
            select_full_mix(&clip, path)?;
            Ok((clip, range, file))
        }
        Err(native_error) => {
            let info = crate::probe::probe(path).with_context(|| format!("Windows could not open the video: {native_error}"))?;
            ensure!(info.fragmented && info.video_codec == "h264", "Windows could not open the video: {native_error}");
            // The Windows editing API needs a flat MP4 for ClipVault recordings.
            // Keep compressed samples and their presentation trims via the existing cutter.
            let flat = work.join(format!("source-{id}.mp4"));
            let source = crate::cut::CutSource {
                path: path.into(),
                from_s: range.start as f64 / TICKS_PER_SECOND as f64,
                to_s: Some(range.end as f64 / TICKS_PER_SECOND as f64),
            };
            crate::cut::cut(&[source], &flat, None, &mut |_| {}, &control.cancelled).map_err(|error| {
                if error.is::<crate::cut::CutCancelled>() {
                    RenderCancelled.into()
                } else {
                    error.context("Prepare the recording for Windows media editing")
                }
            })?;
            let file = storage_file(&flat)?;
            let clip = MediaClip::CreateFromFileAsync(&file)?.get()?;
            select_full_mix(&clip, &flat)?;
            let actual = positive_ticks(clip.OriginalDuration()?)?;
            Ok((clip, Span { start: 0, end: actual.min(range.len()) }, file))
        }
    }
}

fn embedded_audio(clip: &MediaClip) -> Result<Option<BackgroundAudioTrack>> {
    let audio = clip.EmbeddedAudioTracks()?;
    if audio.Size()? == 0 {
        return Ok(None);
    }
    let selected = audio.GetAt(clip.SelectedEmbeddedAudioTrackIndex()?)?;
    Ok(Some(BackgroundAudioTrack::CreateFromEmbeddedAudioTrack(&selected)?))
}

fn append_shot_audio(
    tracks: &windows::Foundation::Collections::IVector<BackgroundAudioTrack>,
    clip: &MediaClip, range: Span, at: u64, gain: f64,
) -> Result<()> {
    if gain == 0.0 { return Ok(()); }
    if let Some(track) = embedded_audio(clip)? {
        let original = track.OriginalDuration()?;
        let range = Span { end: range.end.min(positive_ticks(original)?), ..range };
        if !range.is_empty() {
            track.SetTrimTimeFromStart(ticks(range.start)?)?;
            track.SetTrimTimeFromEnd(trim_duration(original, range)?)?;
            track.SetDelay(ticks(at)?)?;
            track.SetVolume(gain)?;
            tracks.Append(&track)?;
        }
    }
    Ok(())
}

struct ConformedWindow {
    start_tick: u64,
    first_frame: u64,
    picture_shots: HashMap<u64, (NativeGrid, ShotGrid)>,
}

impl ConformedWindow {
    fn anchor(start_tick: u64, fps: u32) -> Option<u64> {
        first_frame(start_tick, fps).filter(|&frame| frame_tick(frame, fps) == start_tick)
    }

    fn plan<'a>(project: &'a Project, start_tick: u64, cadences: &mut CadenceProbes<'a>) -> Option<Self> {
        let fps = project.canvas.fps;
        let first_frame = Self::anchor(start_tick, fps)?;

        let mut start = 0;
        let mut conform = false;
        let mut picture_shots = HashMap::new();
        // Consecutive trims from one source reuse one picture origin. A split
        // still owns its own transform and audio, with the original cadence.
        for run in project.shots.chunk_by(|left, right| {
            matches!((&left.source, &right.source), (Source::Asset(a), Source::Asset(b)) if a == b)
                && left.range.end == right.range.start
        }) {
            let head = &run[0];
            let range = Span { start: head.range.start, end: run.last()?.range.end };
            let mapping = ShotGrid { timeline_start: start, range, fps };
            start += range.len();
            let Source::Asset(id) = head.source else { continue; };
            let Some(asset) = project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video) else { continue; };
            let grid = match cadences.cadence(&asset.path)? {
                CadenceRecord::Conforming(grid) => grid,
                CadenceRecord::Native { flat_avc: true, .. } => {
                    let mut cut = mapping.timeline_start;
                    // Native clips keep continuous trims and embedded audio. A
                    // cut must be exact even after rebasing a playback window.
                    for shot in run {
                        if !shot.visual_transform.is_identity() || !Self::exact_cut(cut, fps) {
                            return None;
                        }
                        cut += shot.range.len();
                    }
                    if !Self::exact_cut(cut, fps) { return None; }
                    continue;
                }
                CadenceRecord::Native { .. } => return None,
            };
            let first = picture_grid::first_frame(mapping.timeline_start, fps)?;
            let after = picture_grid::first_frame(start, fps)?;
            if first < after && mapping.picture_at(grid, after - 1).is_none() { return None; }
            let mut shot_at = mapping.timeline_start;
            for shot in run {
                conform |= grid.needs_conform(shot.range, shot_at, fps);
                picture_shots.insert(shot.id, (grid, mapping));
                shot_at += shot.range.len();
            }
        }
        conform.then_some(Self { start_tick, first_frame, picture_shots })
    }

    fn exact_cut(at: u64, fps: u32) -> bool {
        (u128::from(at) * u128::from(fps)) % u128::from(TICKS_PER_SECOND) == 0
    }

    fn frame_at_or_after(&self, local_time: u64, fps: u32) -> u64 {
        first_frame(self.start_tick + local_time, fps).expect("validated project has a frame grid")
    }

    fn local_tick(&self, frame: u64, fps: u32) -> u64 {
        frame_tick(frame - self.first_frame, fps)
    }
}

fn build(project: &Project, work: &Path, control: &RenderControl) -> Result<MediaComposition> {
    build_with_picture_lead_in(project, work, control, 0, None)
}

fn build_with_picture_lead_in(
    project: &Project, work: &Path, control: &RenderControl, first_picture_lead_in: u64,
    grid: Option<&ConformedWindow>,
) -> Result<MediaComposition> {
    let composition = MediaComposition::new()?;
    let clips = composition.Clips()?;
    let tracks = composition.BackgroundAudioTracks()?;
    let mut shot_at = 0;
    let mut picture_end = 0;
    for shot in &project.shots {
        control.check()?;
        let fps = project.canvas.fps;
        let shot_end = shot_at + shot.range.len();
        let planned = grid.and_then(|grid| grid.picture_shots.get(&shot.id)).copied();
        let native_video = grid.is_some() && planned.is_none()
            && matches!(shot.source, Source::Asset(id)
                if project.asset(id).is_some_and(|asset| asset.info.kind == AssetKind::Video));
        let frames = grid.map(|grid| grid.frame_at_or_after(shot_at, fps)..grid.frame_at_or_after(shot_end, fps));
        let display_end = match (&frames, grid) {
            (Some(frames), Some(grid)) if !native_video => grid.local_tick(frames.end, fps).min(project.duration()),
            _ => shot_end,
        };
        if native_video {
            ensure!(picture_end == shot_at, "Native clip start is outside its planned picture cut");
        }
        let display_len = display_end - picture_end;
        let mut shot_gain = shot.gain;
        let (clip, range) = (|| -> Result<(MediaClip, Span)> {
            let range = shot.range;
            let frame = match &shot.source {
                Source::Asset(id) => {
                    let asset = project.asset(*id).context("Shot source is missing")?;
                    match asset.info.kind {
                        AssetKind::Video => {
                            let (clip, range, file) = open_video(&asset.path, range, work, shot.id, control)?;
                            if native_video {
                                ensure!(range.len() == shot.range.len(),
                                    "Native clip changed after planning its picture cut");
                            }
                            if let Some(fade) = shot.audio_fade.filter(|_| shot.gain > 0.0) {
                                let path = work.join(format!("fade-shot-{}.wav", shot.id));
                                if let Some(track) = fades::stage(&asset.path, true, shot.range, fade, &path, control)? {
                                    track.SetDelay(ticks(shot_at)?)?;
                                    track.SetVolume(shot.gain)?;
                                    tracks.Append(&track)?;
                                    shot_gain = 0.0;
                                }
                            }
                            if let Some((native, mapping)) = planned {
                                // Picture cuts follow the project grid. Original audio
                                // keeps its exact, independently positioned source trim.
                                append_shot_audio(&tracks, &clip, range, shot_at, shot_gain)?;
                                shot_gain = 0.0;
                                let frames = frames.clone().context("Missing project picture window")?;
                                if frames.is_empty() { return Ok((clip, Span { start: 0, end: 0 })); }
                                let path = work.join(format!("grid-{}.mp4", shot.id));
                                reframe::selected(&path, &asset.path, native, mapping, frames, control)?;
                                let file = storage_file(&path)?;
                                let picture = MediaClip::CreateFromFileAsync(&file)?.get()?;
                                let original = positive_ticks(picture.OriginalDuration()?)?;
                                let picture = if shot.visual_transform.is_identity() {
                                    picture
                                } else {
                                    visual_transforms::video(
                                        &file, &picture, Span { start: 0, end: original },
                                        shot.visual_transform, project.canvas,
                                        &work.join(format!("picture-{}.mp4", shot.id)), control,
                                    )?.0
                                };
                                return Ok((picture, Span { start: 0, end: display_len }));
                            }
                            if !shot.visual_transform.is_identity() {
                                append_shot_audio(&tracks, &clip, range, shot_at, shot_gain)?;
                                // Only the first visible picture can have a new in-point
                                // from slicing a playback proxy. Its original audio trim
                                // has already been applied above.
                                let lead_in = if shot_at == 0 && range.start >= first_picture_lead_in {
                                    first_picture_lead_in
                                } else {
                                    0
                                };
                                let prep = Span { start: range.start - lead_in, end: range.end };
                                let (picture, staged) = visual_transforms::video(
                                    &file, &clip, prep, shot.visual_transform, project.canvas,
                                    &work.join(format!("picture-{}.mp4", shot.id)), control,
                                )?;
                                return Ok((picture, Span { start: lead_in, end: staged.end }));
                            }
                            return Ok((clip, range));
                        }
                        AssetKind::Image => stills::decode(
                            &storage_file(&asset.path)?, project.canvas, shot.visual_transform,
                        )?,
                        AssetKind::Audio => bail!("A visual shot cannot use an audio source"),
                    }
                }
                Source::Title(text) => title::draw(project.canvas, text)?,
                Source::Color(color) => stills::solid(project.canvas, *color),
            };
            let range = if grid.is_some() { Span { start: 0, end: display_len } } else { range };
            Ok((stills::clip(frame, ticks(range.end.max(1))?, &work.join(format!("still-{}.jpg", shot.id)))?, range))
        })().with_context(|| format!("Open visual shot {}", shot.id))?;
        if !range.is_empty() {
            clip.SetTrimTimeFromStart(ticks(range.start)?)?;
            clip.SetTrimTimeFromEnd(trim_duration(clip.OriginalDuration()?, range)?)?;
            clip.SetVolume(shot_gain)?;
            clips.Append(&clip)?;
        }
        shot_at = shot_end;
        picture_end = display_end;
    }

    let tail = project.duration().saturating_sub(picture_end);
    if tail > 0 {
        let frame = stills::solid(project.canvas, [0, 0, 0]);
        clips.Append(&stills::clip(frame, ticks(tail)?, &work.join("audio-tail.jpg"))?)?;
    }

    for sound in &project.sounds {
        control.check()?;
        let asset = project.asset(sound.asset).context("Sound source is missing")?;
        if let Some(fade) = sound.audio_fade {
            if sound.gain == 0.0 {
                continue;
            }
            let path = work.join(format!("fade-sound-{}.wav", sound.id));
            let track = fades::stage(&asset.path, asset.info.kind == AssetKind::Video, sound.range, fade, &path, control)?
                .context("The selected sound source has no audio")?;
            track.SetDelay(ticks(sound.at)?)?;
            track.SetVolume(sound.gain)?;
            tracks.Append(&track)?;
            continue;
        }
        let (track, mut range) = (|| -> Result<(BackgroundAudioTrack, Span)> {
            if asset.info.kind == AssetKind::Video {
                let (clip, range, _) = open_video(&asset.path, sound.range, work, sound.id, control)?;
                let audio = embedded_audio(&clip)?.context("The video has no audio tracks")?;
                return Ok((audio, range));
            }
            let input = storage_file(&asset.path)?;
            Ok((BackgroundAudioTrack::CreateFromFileAsync(&input)?.get()?, sound.range))
        })().with_context(|| format!("Open audio {}", asset.path.display()))?;
        let original = track.OriginalDuration()?;
        if asset.info.kind == AssetKind::Video {
            range.end = range.end.min(positive_ticks(original)?);
            if range.start >= range.end {
                continue;
            }
        }
        track.SetTrimTimeFromStart(ticks(range.start)?)?;
        track.SetTrimTimeFromEnd(trim_duration(original, range)?)?;
        track.SetDelay(ticks(sound.at)?)?;
        track.SetVolume(sound.gain)?;
        tracks.Append(&track)?;
    }
    captions::apply(&composition, project, work, control)?;
    Ok(composition)
}


fn profile(canvas: Canvas) -> Result<MediaEncodingProfile> {
    let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)?;
    let video = profile.Video()?;
    video.SetWidth(canvas.width)?;
    video.SetHeight(canvas.height)?;
    video.FrameRate()?.SetNumerator(canvas.fps)?;
    video.FrameRate()?.SetDenominator(1)?;
    video.PixelAspectRatio()?.SetNumerator(1)?;
    video.PixelAspectRatio()?.SetDenominator(1)?;
    let bitrate = (u64::from(canvas.width) * u64::from(canvas.height) * u64::from(canvas.fps) / 8)
        .clamp(1_500_000, 40_000_000) as u32;
    video.SetBitrate(bitrate)?;
    profile.SetVideo(&video)?;
    Ok(profile)
}

fn render_native(
    composition: &MediaComposition, path: &Path, canvas: Canvas, normalize_color: bool, control: &RenderControl,
) -> Result<()> {
    control.check()?;
    fs::File::create_new(path)?;
    let destination = storage_file(path)?;
    let profile = profile(canvas)?;
    if normalize_color {
        let values = profile.Video()?.Properties()?;
        let signal = crate::mp4::ColorDescription::windows_editor_sdr(canvas.height);
        for (key, mut value) in crate::mf::h264::BT709_LIMITED_ATTRIBUTES {
            if key == MF_MT_YUV_MATRIX && signal == crate::mp4::ColorDescription::EDITOR_SD {
                // The profile signals the composition's coefficients. Changing this
                // attribute alone does not change the pixels that Windows renders.
                value = MFVideoTransferMatrix_BT601.0 as u32;
            }
            values.Insert(key, &windows::Foundation::PropertyValue::CreateUInt32(value)?)?;
        }
    }
    let operation = composition.RenderToFileWithProfileAsync(&destination, MediaTrimmingPreference::Precise, &profile)
        .context("Start the Windows MP4 encoder")?;
    let progress = Arc::clone(&control.progress);
    let _ = operation.SetProgress(&AsyncOperationProgressHandler::new(move |_, value: &f64| {
        if value.is_finite() {
            let fraction = (value / 100.0).clamp(0.0, 0.99) as f32;
            progress.fetch_max(fraction.to_bits(), Ordering::Relaxed);
        }
        Ok(())
    }));

    let mut cancellation_sent = false;
    let status = loop {
        let status = operation.Status()?;
        if status != AsyncStatus::Started {
            break status;
        }
        if !cancellation_sent && control.check().is_err() {
            // Continue waiting for a terminal status before removing staging files.
            let _ = operation.Cancel();
            cancellation_sent = true;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let result = operation.GetResults();
    let _ = operation.Close();
    if status == AsyncStatus::Canceled {
        control.check()?;
        bail!("The Windows MP4 encoder stopped unexpectedly");
    }
    let reason = result.context("Windows MP4 encoding failed")?;
    ensure!(status == AsyncStatus::Completed && reason == TranscodeFailureReason::None,
        "Windows could not encode this composition ({reason:?})");
    Ok(())
}

/// Render an H.264/AAC MP4, publishing a complete file without overwriting.
pub fn render(project: &Project, destination: &Path, control: &RenderControl) -> Result<()> {
    project.validate()?;
    control.check()?;
    let grid = ConformedWindow::plan(project, 0, &mut CadenceProbes::default());
    render_with_picture_lead_in(project, destination, control, 0, grid.as_ref())
}

/// Render a disposable playback window. A preceding picture phase is used
/// only for staging the first shot's framing. Proxy video and audio still
/// start at the requested project frame.
pub fn render_preview_window(
    project: &Project, window: Span, destination: &Path, control: &RenderControl,
) -> Result<()> {
    let segment = project.slice(window)?;
    control.check()?;
    let mut cadences = CadenceProbes::default();
    let grid = ConformedWindow::plan(project, window.start, &mut cadences);
    let lead_in = if grid.is_some() {
        0
    } else {
        unconformed_playback_lead_in(project, window.start, &mut cadences)
    };
    render_with_picture_lead_in(&segment, destination, control, lead_in, grid.as_ref())
}

/// A single playback request's start, framing context and picture plan.
pub struct PreparedPreviewWindow<'a> {
    project: &'a Project,
    start: u64,
    lead_in: u64,
    grid: Option<ConformedWindow>,
}

impl<'a> PreparedPreviewWindow<'a> {
    pub fn new(project: &'a Project, nominal_start: u64, control: &RenderControl) -> Result<Self> {
        project.validate()?;
        control.check()?;
        let fps = project.canvas.fps;
        let mut cadences = CadenceProbes::default();
        let mut grid = ConformedWindow::plan(project, nominal_start, &mut cadences);
        let mut start = nominal_start;
        if grid.is_none() {
            let aligned = align_framed_preview_start(
                project, nominal_start, nominal_start, TICKS_PER_SECOND, false, &mut cadences,
            );
            if ConformedWindow::anchor(aligned, fps).is_some() {
                start = aligned;
                // An off-grid start never inspected the project. Changing
                // from one on-grid start to another cannot change eligibility.
                if ConformedWindow::anchor(nominal_start, fps).is_none() {
                    grid = ConformedWindow::plan(project, start, &mut cadences);
                }
            }
        }
        let lead_in = if grid.is_some() {
            0
        } else {
            unconformed_playback_lead_in(project, start, &mut cadences)
        };
        Ok(Self { project, start, lead_in, grid })
    }

    pub fn start(&self) -> u64 { self.start }
    pub fn lead_in(&self) -> u64 { self.lead_in }

    pub fn render(self, end: u64, destination: &Path, control: &RenderControl) -> Result<()> {
        let segment;
        let project = if self.start == 0 && end == self.project.duration() {
            self.project
        } else {
            segment = self.project.slice(Span { start: self.start, end })?;
            &segment
        };
        render_with_picture_lead_in(project, destination, control, self.lead_in, self.grid.as_ref())
    }
}

/// Amount of framing context preceding a playback window. Playback uses a
/// full repeat of the source and project clocks that is exact in 100 ns ticks.
pub fn playback_picture_lead_in(project: &Project, start: u64) -> u64 {
    let mut cadences = CadenceProbes::default();
    if ConformedWindow::plan(project, start, &mut cadences).is_some() { return 0; }
    unconformed_playback_lead_in(project, start, &mut cadences)
}

fn unconformed_playback_lead_in<'a>(
    project: &'a Project, start: u64, cadences: &mut CadenceProbes<'a>,
) -> u64 {
    const MAX_PHASE_PERIOD: u64 = 126 * TICKS_PER_SECOND;
    let fps = project.canvas.fps;
    let aligned = align_framed_preview_start(project, start, start, MAX_PHASE_PERIOD, true, cadences);
    let snapped = cv_core::editor::frame_tick(cv_core::editor::frame_number(aligned, fps), fps);
    if aligned.abs_diff(snapped) <= 1 { start - aligned } else { 0 }
}

fn render_with_picture_lead_in(
    project: &Project, destination: &Path, control: &RenderControl, first_picture_lead_in: u64,
    grid: Option<&ConformedWindow>,
) -> Result<()> {
    project.validate()?;
    ensure!(project.duration() > 0, "The editor timeline is empty");
    control.check()?;
    let _apartment = Apartment::enter()?;
    let absolute = std::path::absolute(destination)?;
    ensure!(absolute.extension().and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4")), "Choose an MP4 filename for the export");
    ensure!(!absolute.try_exists()?, "This file already exists. Choose a new filename.");
    let parent = absolute.parent().context("Choose an export folder")?;
    let work = tempfile::Builder::new().prefix(".clipvault-editor-").tempdir_in(parent)?;
    let staged = work.path().join("render.mp4");
    {
        let composition = build_with_picture_lead_in(project, work.path(), control, first_picture_lead_in, grid)?;
        render_native(&composition, &staged, project.canvas, color::can_normalize(project), control)?;
    }
    control.check()?;
    let remuxed = work.path().join("frame-grid.mp4");
    let staged = if cadence::normalize(&staged, &remuxed, project.canvas.fps, project.duration(), control)? {
        remuxed
    } else {
        staged
    };
    let info = crate::probe::probe(&staged).context("Check the rendered MP4")?;
    ensure!(
        info.video_codec == "h264" && info.width == project.canvas.width && info.height == project.canvas.height,
        "The rendered MP4 does not match the selected canvas",
    );
    let expected_duration = project.duration() as f64 / TICKS_PER_SECOND as f64;
    let tolerance = (2.0 / f64::from(project.canvas.fps)).max(0.05);
    ensure!(
        info.duration > 0.0 && (info.duration - expected_duration).abs() <= tolerance,
        "Windows produced {:.3} seconds for a {:.3}-second timeline", info.duration, expected_duration,
    );
    control.check()?;
    crate::mp4::presentation::limit(&staged, project.duration())
        .context("Set the exact presentation duration on the rendered MP4")?;
    fs::OpenOptions::new().write(true).open(&staged)?.sync_all()?;
    let from = HSTRING::from(staged.as_os_str());
    let to = HSTRING::from(absolute.as_os_str());
    let _commit = control.commit();
    control.check()?;
    if let Err(error) = unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) } {
        if absolute.symlink_metadata().is_ok() { bail!("This file already exists. Choose a new filename."); }
        return Err(error).with_context(|| format!("Publish without replacing {}", absolute.display()));
    }
    control.progress.store(1.0f32.to_bits(), Ordering::Relaxed);
    Ok(())
}

fn black_frame(project: &Project, at: u64, width: u32, height: u32) -> Result<RgbaImage> {
    let mut frame = RgbaImage::from_pixel(width, height, image::Rgba([0, 0, 0, 255]));
    captions::draw_at(&mut frame, project, at)?;
    Ok(frame)
}

// Older project documents can end a video shot at the longer AAC track boundary.
fn past_source_picture(project: &Project, at: u64) -> bool {
    let mut start = 0;
    for shot in &project.shots {
        let end = start + shot.range.len();
        if at < end {
            let Source::Asset(id) = shot.source else { return false; };
            let Some(asset) = project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video) else { return false; };
            let source_time = shot.range.start + (at - start);
            return crate::mp4::reader::Mp4Reader::open(&asset.path).ok()
                .and_then(|reader| picture_duration(&reader)).is_some_and(|length| source_time >= length);
        }
        start = end;
    }
    true
}

/// Decode the nearest composed frame at the editor playhead on a media worker.
pub fn thumbnail(project: &Project, at: u64, width: u32, height: u32) -> Result<RgbaImage> {
    project.validate()?;
    ensure!(project.duration() > 0, "The editor timeline is empty");
    ensure!(width > 0 && height > 0 && width <= 4096 && height <= 4096, "Invalid preview size");
    let fps = project.canvas.fps;
    let last = cv_core::editor::last_frame(project.duration(), fps).context("Missing final preview frame")?;
    let at = at.min(cv_core::editor::frame_tick(last, fps));
    if at >= project.visual_duration() { return black_frame(project, at, width, height); }
    match scrub::picture(project, at, width, height) {
        Ok(Some(mut frame)) => {
            captions::draw_at(&mut frame, project, at)?;
            return Ok(frame);
        }
        Ok(None) => (),
        Err(error) => tracing::debug!(%error, "Fall back to the Windows editor preview"),
    }
    thumbnail_winrt(project, at, width, height)
}

/// Keep a playback window on the shot's original phase when it takes at most
/// a short additional lead-in.
pub fn framed_preview_start(project: &Project, at: u64, nominal_start: u64) -> u64 {
    let mut cadences = CadenceProbes::default();
    if ConformedWindow::plan(project, at, &mut cadences).is_some() { return nominal_start; }
    align_framed_preview_start(project, at, nominal_start, TICKS_PER_SECOND, false, &mut cadences)
}

// A 30000/1001 source in a 24 fps project repeats phases after 1001 output frames.
const MAX_THUMBNAIL_PHASE_PERIOD: u64 = 42 * TICKS_PER_SECOND;

fn align_framed_preview_start<'a>(
    project: &'a Project, at: u64, nominal_start: u64, max_extra: u64, integral_ticks: bool,
    cadences: &mut CadenceProbes<'a>,
) -> u64 {
    let mut shot_start = 0;
    for shot in &project.shots {
        let end = shot_start + shot.range.len();
        if at < end {
            if shot_start < nominal_start && !shot.visual_transform.is_identity() {
                if let Source::Asset(id) = shot.source {
                    if let Some(asset) = project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video) {
                        let offset = nominal_start - shot_start;
                        // Keep preparation bounded even for a late seek into a long shot.
                        if offset <= 3 * TICKS_PER_SECOND / 2 {
                            return shot_start;
                        }
                        let fps = project.canvas.fps;
                        if let Some(mut period) = cadences.phase_period_frames(&asset.path, fps) {
                            if integral_ticks {
                                let repeats = (1..=u64::from(fps)).find(|repeats| {
                                    (u128::from(*repeats) * u128::from(period) * u128::from(TICKS_PER_SECOND))
                                        % u128::from(fps) == 0
                                }).unwrap();
                                period *= repeats;
                            }
                            let period_ticks = cv_core::editor::frame_tick(period, fps);
                            if period_ticks <= max_extra {
                                let frames_before = offset as u128 * u128::from(fps) / u128::from(TICKS_PER_SECOND);
                                let cycles = frames_before as u64 / period;
                                return shot_start + cv_core::editor::frame_tick(cycles * period, fps);
                            }
                        }
                    }
                }
            }
            break;
        }
        shot_start = end;
    }
    nominal_start
}

fn thumbnail_winrt(project: &Project, at: u64, width: u32, height: u32) -> Result<RgbaImage> {
    let _apartment = Apartment::enter()?;
    let scratch = cv_core::paths::data_dir().join("editor-preview");
    fs::create_dir_all(&scratch)?;
    let work = tempfile::Builder::new().prefix("frame-").tempdir_in(scratch)?;
    let window = Span {
        start: align_framed_preview_start(
            project, at, at.saturating_sub(TICKS_PER_SECOND / 2), MAX_THUMBNAIL_PHASE_PERIOD, false,
            &mut CadenceProbes::default(),
        ),
        end: at.saturating_add(TICKS_PER_SECOND / 2).min(project.duration()),
    };
    let mut nearby = project.slice(window)?;
    nearby.sounds.clear();
    nearby.captions.clear();
    for shot in &mut nearby.shots { shot.audio_fade = None; }
    let composition = build(&nearby, work.path(), &RenderControl::default())?;
    let requested = composition.GetThumbnailAsync(
        ticks(at - window.start)?,
        width as i32,
        height as i32,
        VideoFramePrecision::NearestFrame,
    )?.get();
    let image = match requested {
        Ok(image) => image,
        Err(_) if past_source_picture(project, at) => return black_frame(project, at, width, height),
        Err(error) => return Err(error).context("Read the composed preview frame"),
    };
    let mut frame = read_thumbnail(&image)?;
    captions::draw_at(&mut frame, project, at)?;
    Ok(frame)
}

fn read_thumbnail(image: &ImageStream) -> Result<RgbaImage> {
    let size = u32::try_from(image.Size()?).context("Preview frame is too large")?;
    let reader = DataReader::CreateDataReader(&image.GetInputStreamAt(0)?)?;
    ensure!(reader.LoadAsync(size)?.get()? == size, "The preview frame is incomplete");
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(image::load_from_memory(&bytes)?.to_rgba8())
}

#[cfg(test)]
#[test]
fn source_thumbnail_preserves_still_aspect_and_leaves_no_staged_files() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("comparison.png");
    let mut source = RgbaImage::from_pixel(180, 300, image::Rgba([20, 140, 180, 255]));
    for (_, y, pixel) in source.enumerate_pixels_mut() {
        if y < 150 { *pixel = image::Rgba([240, 180, 20, 255]); }
    }
    source.save(&path)?;
    let info = probe(&path)?;
    let picture = source_thumbnail(&path, info, 120)?;
    assert_eq!(picture.dimensions(), (72, 120));
    let top = picture.get_pixel(36, 25);
    let bottom = picture.get_pixel(36, 95);
    assert!(top[0] > top[2] && bottom[2] > bottom[0]);
    assert_eq!(fs::read_dir(scratch.path())?.count(), 1);
    assert_eq!(image::open(path)?.to_rgba8(), source);
    Ok(())
}
