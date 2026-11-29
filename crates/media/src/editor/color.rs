//! Signal the native SDR composition only for source colors that Windows can normalize.

use crate::{
    h264::avcc_matches_color,
    mp4::{reader::{Mp4Reader, TrackKind}, Codec, ColorDescription},
};
use cv_core::editor::{AssetKind, Project, Source};
use std::{collections::HashSet, path::Path};

pub(super) fn can_normalize(project: &Project) -> bool {
    let mut checked = HashSet::new();
    !project.shots.is_empty() && project.shots.iter().all(|shot| {
        let Source::Asset(id) = shot.source else { return false };
        let Some(asset) = project.asset(id) else { return false };
        asset.info.kind == AssetKind::Video && shot.visual_transform.is_identity()
            && (!checked.insert(id) || supported_source(&asset.path))
    })
}

fn supported_source(path: &Path) -> bool {
    let Ok(reader) = Mp4Reader::open(path) else { return false };
    let mut video = reader.tracks.iter().filter(|t| t.kind == TrackKind::Video);
    let Some(track) = video.next() else { return false };
    if !track.enabled || !track.stable_avc_config || video.next().is_some() {
        return false;
    }
    let Codec::H264 { avcc, color: Some(color) } = &track.codec else { return false };
    let Some(color) = color.description() else { return false };
    matches!(color, ColorDescription::EDITOR_SD
        | ColorDescription { primaries: 1, transfer: 1, matrix: 1, .. }
        | ColorDescription { primaries: 6, transfer: 6, matrix: 6, full_range: false })
        && avcc_matches_color(avcc, color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        h264::{annexb_to_avcc, build_avcc},
        mf::h264::{EncoderChoice, EncoderConfig, RateControl, VideoEncoder},
        mp4::{flat::FlatWriter, SampleRef, TrackSpec, VideoColor},
        thumb::frame_at_time,
    };
    use anyhow::{Context, Result};
    use cv_core::editor::Canvas;

    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 192;
    const FPS: u32 = 25;
    const AREA: usize = (WIDTH * HEIGHT) as usize;

    fn input(path: &Path, color: Option<ColorDescription>, yuv: [u8; 3]) -> Result<()> {
        let mut encoder = VideoEncoder::new_preserving_color(None, EncoderConfig {
            width: WIDTH, height: HEIGHT, fps: FPS, gop: FPS,
            rate: RateControl::Cbr { kbps: 800 }, choice: EncoderChoice::Software, realtime: false,
        }, color)?;
        let mut image = vec![yuv[0]; AREA * 3 / 2];
        for uv in image[AREA..].chunks_exact_mut(2) {
            uv.copy_from_slice(&yuv[1..]);
        }
        let mut packets = Vec::new();
        for i in 0..FPS {
            packets.extend(encoder.encode_cpu(&image, i64::from(i) * 400_000, i == 0)?);
        }
        packets.extend(encoder.finish()?);
        let first = annexb_to_avcc(&packets.first().context("Missing test picture")?.data);
        let avcc = build_avcc(first.sps.as_deref().context("Missing test SPS")?,
            first.pps.as_deref().context("Missing test PPS")?);
        let mut output = FlatWriter::new(path, &[TrackSpec {
            id: 1, timescale: 25_000, codec: Codec::H264 { avcc, color: color.map(VideoColor::nclx) },
            width: WIDTH as u16, height: HEIGHT as u16, name: "Video".into(),
            enabled: true, default_duration: 1_000,
        }], 0)?;
        for packet in packets {
            let packet = annexb_to_avcc(&packet.data);
            output.add(0, &SampleRef { data: &packet.data, duration: 1_000, sync: packet.idr, cts: 0 })?;
        }
        output.finish(path, None)?;
        Ok(())
    }

    fn description(path: &Path) -> Result<Option<ColorDescription>> {
        let reader = Mp4Reader::open(path)?;
        let video = reader.video().context("Missing rendered picture")?;
        let Codec::H264 { color, .. } = &reader.tracks[video].codec else { anyhow::bail!("Expected AVC") };
        Ok(color.as_ref().and_then(VideoColor::description))
    }

    fn verify_picture(path: &Path, expected: [u8; 3]) -> Result<()> {
        let reader = Mp4Reader::open(path)?;
        let video = reader.video().context("Missing picture")?;
        for at in [0.4, 1.4, 2.4] {
            let (frame, _) = frame_at_time(&reader, video, at)?;
            let (width, height) = (frame.width as usize, frame.height as usize);
            let center = width * (height / 2) + width / 2;
            let chroma = width * height + width * (height / 4) + (width / 2 & !1);
            for (actual, reference) in [frame.nv12[center], frame.nv12[chroma], frame.nv12[chroma + 1]]
                .into_iter().zip(expected)
            {
                assert!(actual.abs_diff(reference) <= 4, "at {at}s: {actual} vs {reference}");
            }
        }
        Ok(())
    }

    #[test]
    fn native_editor_signals_the_converted_sdr_range_and_leaves_unknown_sources_unlabelled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let limited = dir.path().join("limited.mp4");
        let full = dir.path().join("full.mp4");
        let limited_601 = dir.path().join("limited-601.mp4");
        let full_601 = dir.path().join("full-601.mp4");
        let unknown = dir.path().join("unknown.mp4");
        // Same solid picture encoded under each BT.709 nominal range.
        input(&limited, Some(ColorDescription::BT709_LIMITED), [100, 100, 154])?;
        input(&full, Some(ColorDescription { full_range: true, ..ColorDescription::BT709_LIMITED }), [98, 96, 158])?;
        let bt601 = ColorDescription { primaries: 6, transfer: 6, matrix: 6, full_range: false };
        input(&limited_601, Some(bt601), [102, 97, 156])?;
        input(&full_601, Some(ColorDescription { full_range: true, ..bt601 }), [100, 93, 159])?;
        input(&unknown, None, [100, 100, 154])?;
        assert!(!supported_source(&full_601));
        assert!(!supported_source(&unknown));

        let mut project = Project::default();
        project.canvas = Canvas { width: WIDTH, height: HEIGHT, fps: FPS };
        for path in [&limited, &full, &limited_601] {
            let id = project.import(path.clone(), super::super::probe(path)?)?;
            project.append(id)?;
        }
        let output = dir.path().join("normalized.mp4");
        assert!(can_normalize(&project));
        super::super::render(&project, &output, &super::super::RenderControl::default())?;
        assert_eq!(description(&output)?, Some(ColorDescription::EDITOR_SD));
        verify_picture(&output, [102, 97, 156])?;

        let mut round_trip = Project::default();
        round_trip.canvas = project.canvas;
        let id = round_trip.import(output.clone(), super::super::probe(&output)?)?;
        round_trip.append(id)?;
        assert!(can_normalize(&round_trip));
        let restored = dir.path().join("round-trip.mp4");
        super::super::render(&round_trip, &restored, &super::super::RenderControl::default())?;
        assert_eq!(description(&restored)?, Some(ColorDescription::EDITOR_SD));
        verify_picture(&restored, [102, 97, 156])?;

        // The native matrix changes at 576 lines, regardless of width.
        project.canvas.height = 578;
        let output = dir.path().join("normalized-hd.mp4");
        super::super::render(&project, &output, &super::super::RenderControl::default())?;
        assert_eq!(description(&output)?, Some(ColorDescription::BT709_LIMITED));
        verify_picture(&output, [100, 100, 154])?;
        project.canvas.height = HEIGHT;

        for path in [full_601, unknown] {
            let info = super::super::probe(&path)?;
            let id = project.import(path, info)?;
            project.append(id)?;
        }
        assert!(!can_normalize(&project));
        let output = dir.path().join("unknown-output.mp4");
        super::super::render(&project, &output, &super::super::RenderControl::default())?;
        assert_eq!(description(&output)?, None);
        Ok(())
    }
}
