//! Render the same caption card in the native export and the scrub preview.
use super::{stills, title, RenderControl};
use anyhow::Result;
use cv_core::editor::{frame_tick, Canvas, CaptionPosition, OverlayStyle, Project, Span, TitlePosition, TitleSize, TICKS_PER_SECOND};
use std::collections::BTreeMap;
use std::path::Path;
use windows::Foundation::{Rect, TimeSpan};
use windows::Media::Editing::{MediaComposition, MediaOverlay, MediaOverlayLayer};

fn panel(project: &Project, text: &str, style: Option<OverlayStyle>) -> Result<(image::RgbaImage, u32, u32)> {
    let canvas = project.canvas;
    let size = Canvas {
        width: (canvas.width * 88 / 100).max(1),
        height: (canvas.height * if style.is_some() { 42 } else { 18 } / 100).max(1),
        fps: canvas.fps,
    };
    let divisor = match style.map(|s| s.size) {
        None => 22, Some(TitleSize::Small) => 20, Some(TitleSize::Medium) => 13, Some(TitleSize::Large) => 9,
    };
    let frame = title::draw_sized(size, text, (canvas.height / divisor).max(12) as i32)?;
    let (mut left, mut top, mut right, mut bottom) = (size.width, size.height, 0, 0);
    for (x, y, pixel) in frame.enumerate_pixels() {
        if pixel[0] > 12 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    let cropped = if right > left && bottom > top {
        let x = left.saturating_sub((canvas.height / 45).max(2));
        let y = top.saturating_sub((canvas.height / 95).max(2));
        let w = right.saturating_add((canvas.height / 45).max(2)).min(size.width) - x;
        let h = bottom.saturating_add((canvas.height / 95).max(2)).min(size.height) - y;
        image::imageops::crop_imm(&frame, x, y, w, h).to_image()
    } else { frame };
    let x = (canvas.width - cropped.width()) / 2;
    let margin = canvas.height * 6 / 100;
    let position = style.map(|s| s.position).unwrap_or(match project.caption_position {
        CaptionPosition::Top => TitlePosition::Top, CaptionPosition::Bottom => TitlePosition::Bottom,
    });
    let y = match position {
        TitlePosition::Top => margin,
        TitlePosition::Center => canvas.height.saturating_sub(cropped.height()) / 2,
        TitlePosition::Bottom => canvas.height.saturating_sub(margin + cropped.height()),
    };
    Ok((cropped, x, y))
}

pub(super) fn draw_at(frame: &mut image::RgbaImage, project: &Project, at: u64) -> Result<()> {
    for cue in project.captions.iter().filter(|cue| cue.overlay.is_some() && cue.range.start <= at && at < cue.range.end) {
        draw_panel(frame, project, &cue.text, cue.overlay)?;
    }
    let subtitle = project.caption_run_at(at).text;
    if !subtitle.is_empty() { draw_panel(frame, project, &subtitle, None)?; }
    Ok(())
}

fn draw_panel(frame: &mut image::RgbaImage, project: &Project, text: &str, style: Option<OverlayStyle>) -> Result<()> {
    let (original, left, top) = panel(project, text, style)?;
    let (w, h) = frame.dimensions();
    let sx = |n: u32| (u64::from(n) * u64::from(w) / u64::from(project.canvas.width)) as u32;
    let sy = |n: u32| (u64::from(n) * u64::from(h) / u64::from(project.canvas.height)) as u32;
    let card = image::imageops::resize(&original, sx(original.width()).max(1), sy(original.height()).max(1), image::imageops::FilterType::Triangle);
    image::imageops::replace(frame, &card, i64::from(sx(left)), i64::from(sy(top)));
    Ok(())
}

/// Position a WinRT overlay change between the last excluded output frame and the first
/// included frame. The compositor can sample a few 100 ns ticks before a nominal PTS.
fn overlay_boundary(tick: u64, fps: u32, shot_cuts: &[u64]) -> u64 {
    let rate = u128::from(fps);
    let scale = u128::from(TICKS_PER_SECOND);
    let first = (u128::from(tick) * rate).saturating_sub(rate / 2).div_ceil(scale);
    if first == 0 { return 0; }
    let previous_frame = frame_tick(first as u64 - 1, fps);
    let midpoint = (((2 * first - 1) * scale) / (2 * rate)) as u64;
    let next_cut = shot_cuts.partition_point(|&cut| cut <= previous_frame);
    // Windows can render the incoming shot at its fractional cut time. That
    // picture may be held at the next project frame after cadence repair.
    match shot_cuts.get(next_cut) {
        Some(&cut) if cut < midpoint => previous_frame + (cut - previous_frame).div_ceil(2),
        _ => midpoint,
    }
}

pub(super) fn apply(composition: &MediaComposition, project: &Project, work: &Path, control: &RenderControl) -> Result<()> {
    if project.captions.is_empty() { return Ok(()); }
    let shot_cuts: Vec<_> = project.shots.iter().take(project.shots.len().saturating_sub(1))
        .scan(0, |at, shot| {
            *at += shot.range.len();
            Some(*at)
        }).collect();
    let layers = composition.OverlayLayers()?;
    let mut titles: Vec<(MediaOverlayLayer, BTreeMap<u64, u64>)> = Vec::new();
    let append = |layer: &MediaOverlayLayer, text: &str, range: Span, style: Option<OverlayStyle>, filename: String| -> Result<()> {
        control.check()?;
        let start = overlay_boundary(range.start, project.canvas.fps, &shot_cuts);
        let end = overlay_boundary(range.end, project.canvas.fps, &shot_cuts);
        if end <= start { return Ok(()); }
        let (frame, x, y) = panel(project, text, style)?;
        let area = Rect { X: x as f32, Y: y as f32, Width: frame.width() as f32, Height: frame.height() as f32 };
        // WinRT paints the overlay at its end timestamp as well as its start.
        let duration = (end - start).saturating_sub(1).max(1);
        let clip = stills::clip(frame, TimeSpan { Duration: duration as i64 }, &work.join(filename))?;
        let overlay = MediaOverlay::CreateWithPositionAndOpacity(&clip, area, 1.0)?;
        overlay.SetDelay(TimeSpan { Duration: start as i64 })?;
        layer.Overlays()?.Append(&overlay)?;
        Ok(())
    };
    for cue in project.captions.iter().filter(|cue| cue.overlay.is_some()) {
        // Reuse a layer for disjoint titles, keeping later overlapping titles above earlier ones.
        let layer = titles.iter().rposition(|(_, occupied)| occupied.range(..cue.range.end)
            .next_back().is_some_and(|(_, end)| *end > cue.range.start)).map_or(0, |i| i + 1);
        if layer == titles.len() {
            let native = MediaOverlayLayer::new()?;
            layers.Append(&native)?;
            titles.push((native, BTreeMap::new()));
        }
        titles[layer].1.insert(cue.range.start, cue.range.end);
        append(&titles[layer].0, &cue.text, cue.range, cue.overlay, format!("title-overlay-{}.jpg", cue.id))?;
    }
    let subtitles = project.caption_runs();
    if !subtitles.is_empty() {
        let layer = MediaOverlayLayer::new()?;
        for (i, run) in subtitles.iter().enumerate() {
            append(&layer, &run.text, run.range, None, format!("caption-{i}.jpg"))?;
        }
        layers.Append(&layer)?;
    }
    Ok(())
}
