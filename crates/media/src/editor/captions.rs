//! Render the same caption card in the native export and the scrub preview.
use super::{stills, title, RenderControl};
use crate::d3d::Gpu;
use anyhow::{Context, Result};
use cv_core::editor::{frame_tick, Canvas, CaptionPosition, CaptionSize, OverlayStyle, Project, Span, TitleBacking, TitlePosition, TitleSize, TICKS_PER_SECOND};
use std::collections::BTreeMap;
use std::path::Path;
use windows::core::Interface;
use windows::Foundation::{Rect, TimeSpan};
use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_FLAG, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGISurface};
use windows::Media::Editing::{MediaClip, MediaComposition, MediaOverlay, MediaOverlayLayer};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;

fn panel(project: &Project, text: &str, style: Option<OverlayStyle>) -> Result<Option<(image::RgbaImage, u32, u32)>> {
    let canvas = project.canvas;
    let (height_percent, divisor) = match style.map(|style| style.size) {
        Some(TitleSize::Small) => (42, 20),
        Some(TitleSize::Medium) => (42, 13),
        Some(TitleSize::Large) => (42, 9),
        None => match project.caption_size {
            CaptionSize::Standard => (18, 22),
            CaptionSize::Large => (24, 16),
        },
    };
    let size = Canvas {
        width: (canvas.width * 88 / 100).max(1),
        height: (canvas.height * height_percent / 100).max(1),
        fps: canvas.fps,
    };
    let scale = style.map_or(100, |style| style.scale_percent);
    let frame = title::draw_overlay(size, text, (canvas.height / divisor).max(12) as i32, scale)?;
    let (mut left, mut top, mut right, mut bottom) = (size.width, size.height, 0, 0);
    for (x, y, pixel) in frame.enumerate_pixels() {
        if pixel[0] > 12 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right <= left || bottom <= top {
        return Ok(None);
    }
    let pad_x = (canvas.height / 45).max(2);
    let pad_y = (canvas.height / 95).max(2);
    let x = left.saturating_sub(pad_x);
    let y = top.saturating_sub(pad_y);
    let width = right.saturating_add(pad_x).min(size.width) - x;
    let height = bottom.saturating_add(pad_y).min(size.height) - y;
    let mut cropped = image::imageops::crop_imm(&frame, x, y, width, height).to_image();
    let inset_percent = if style.is_some() { 6 } else { project.caption_inset_percent };
    let inset = canvas.height * u32::from(inset_percent) / 100;
    match style {
        Some(style) if style.backing == TitleBacking::None => {
            // White GDI text on black provides a grayscale coverage mask.
            for pixel in cropped.pixels_mut() {
                *pixel = image::Rgba([255, 255, 255, pixel[0]]);
            }
        }
        Some(style) if style.extra_padding_percent != 0 => {
            let padding = canvas.height * u32::from(style.extra_padding_percent) / 100;
            let pad_x = padding.min((canvas.width - width) / 2);
            let available_height = match style.position {
                TitlePosition::Center => canvas.height,
                _ => canvas.height.saturating_sub(inset),
            };
            let pad_y = padding.min(available_height.saturating_sub(height) / 2);
            let mut padded = image::RgbaImage::from_pixel(width + 2 * pad_x, height + 2 * pad_y, image::Rgba([0, 0, 0, 255]));
            image::imageops::replace(&mut padded, &cropped, i64::from(pad_x), i64::from(pad_y));
            cropped = padded;
        }
        _ => {}
    }
    let x = (canvas.width - cropped.width()) / 2;
    let room = canvas.height - cropped.height();
    let position = style.map_or_else(
        || match project.caption_position {
            CaptionPosition::Top => TitlePosition::Top,
            CaptionPosition::Bottom => TitlePosition::Bottom,
        },
        |style| style.position,
    );
    let inset = inset.min(room);
    let y = match position {
        TitlePosition::Top => inset,
        TitlePosition::Center => room / 2,
        TitlePosition::Bottom => room - inset,
    };
    Ok(Some((cropped, x, y)))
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
    let Some((original, left, top)) = panel(project, text, style)? else { return Ok(()); };
    let (w, h) = frame.dimensions();
    let sx = |n: u32| (u64::from(n) * u64::from(w) / u64::from(project.canvas.width)) as u32;
    let sy = |n: u32| (u64::from(n) * u64::from(h) / u64::from(project.canvas.height)) as u32;
    let card = image::imageops::resize(&original, sx(original.width()).max(1), sy(original.height()).max(1), image::imageops::FilterType::Triangle);
    image::imageops::overlay(frame, &card, i64::from(sx(left)), i64::from(sy(top)));
    Ok(())
}

fn transparent_clip(gpu: &Gpu, panel: image::RgbaImage, duration: TimeSpan) -> Result<MediaClip> {
    let (width, height) = panel.dimensions();
    let texture = gpu.texture(width, height, DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE, D3D11_USAGE_DEFAULT, D3D11_CPU_ACCESS_FLAG(0))?;
    // WinRT image-file clips flatten PNG alpha. A Direct3D surface preserves
    // per-pixel alpha and takes premultiplied BGRA. The glyphs are white.
    let mut pixels = panel.into_raw();
    for pixel in pixels.chunks_exact_mut(4) {
        let coverage = pixel[3];
        pixel[..3].fill(coverage);
    }
    gpu.write_bgra(&texture, &pixels, width);
    let surface: IDXGISurface = texture.cast()?;
    let surface: IDirect3DSurface = unsafe { CreateDirect3D11SurfaceFromDXGISurface(&surface) }?.cast()?;
    Ok(MediaClip::CreateFromSurface(&surface, duration)?)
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
    let mut gpu = None;
    let mut append = |layer: &MediaOverlayLayer, text: &str, range: Span, style: Option<OverlayStyle>, filename: String| -> Result<()> {
        control.check()?;
        let start = overlay_boundary(range.start, project.canvas.fps, &shot_cuts);
        let end = overlay_boundary(range.end, project.canvas.fps, &shot_cuts);
        if end <= start { return Ok(()); }
        let Some((frame, x, y)) = panel(project, text, style)? else { return Ok(()); };
        let area = Rect { X: x as f32, Y: y as f32, Width: frame.width() as f32, Height: frame.height() as f32 };
        // WinRT paints the overlay at its end timestamp as well as its start.
        let duration = (end - start).saturating_sub(1).max(1);
        let duration = TimeSpan { Duration: duration as i64 };
        let clip = if style.is_some_and(|style| style.backing == TitleBacking::None) {
            let gpu = match &mut gpu {
                Some(gpu) => gpu,
                empty @ None => empty.insert(Gpu::primary().context("Create the transparent title device")?),
            };
            transparent_clip(gpu, frame, duration).context("Prepare the transparent title")?
        } else {
            stills::clip(frame, duration, &work.join(filename))?
        };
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inset_scale_and_backing_adjust_without_spilling_out_of_canvas() -> Result<()> {
        let mut p = Project::default();
        let text = "Première projection\nMeet at the café";
        for position in [CaptionPosition::Top, CaptionPosition::Bottom] {
            p.caption_position = position;
            p.caption_inset_percent = 6;
            let (original, x, legacy_y) = panel(&p, text, None)?.expect("legacy subtitle panel");
            p.caption_inset_percent = 19;
            let (moved, moved_x, moved_y) = panel(&p, text, None)?.expect("moved subtitle panel");
            assert_eq!(original, moved);
            assert_eq!(x, moved_x);
            let delta = p.canvas.height * 19 / 100 - p.canvas.height * 6 / 100;
            match position {
                CaptionPosition::Top => assert_eq!(moved_y, legacy_y + delta),
                CaptionPosition::Bottom => assert_eq!(legacy_y, moved_y + delta),
            }
        }

        let base = OverlayStyle { position: TitlePosition::Top, ..Default::default() };
        let (original, _, base_y) = panel(&p, text, Some(base))?.expect("legacy title panel");
        let (larger, _, top_y) = panel(&p, text, Some(OverlayStyle { scale_percent: 130, ..base }))?.expect("large title panel");
        assert!(larger.height() > original.height() && larger.width() > original.width());
        assert_eq!(top_y, base_y, "Subtitle inset must not move a title");
        let (padded, _, _) = panel(&p, text, Some(OverlayStyle { extra_padding_percent: 3, ..base }))?.expect("padded title panel");
        let pad = p.canvas.height * 3 / 100;
        assert_eq!(padded.dimensions(), (original.width() + 2 * pad, original.height() + 2 * pad));
        assert_eq!(image::imageops::crop_imm(&padded, pad, pad, original.width(), original.height()).to_image(), original);
        let clear = OverlayStyle { backing: TitleBacking::None, ..base };
        assert_eq!(panel(&p, text, Some(clear))?, panel(&p, text, Some(OverlayStyle { extra_padding_percent: 6, ..clear }))?);

        let long = format!("{}\n{}", "A very long word without much room ".repeat(20), text.repeat(20));
        p.caption_inset_percent = 25;
        for (width, height) in [(16, 16), (16, 256), (240, 640), (1920, 1080)] {
            p.canvas = Canvas { width, height, fps: 25 };
            for body in ["A", &long] {
                for style in [None, Some(OverlayStyle { scale_percent: 175, extra_padding_percent: 6, ..base })] {
                    let candidate = panel(&p, body, style)?;
                    if body == "A" {
                        assert!(candidate.is_some(), "a short overlay disappeared at {width}×{height}");
                    }
                    if let Some((overlay, x, y)) = candidate {
                        assert!(x + overlay.width() <= width && y + overlay.height() <= height);
                    }
                }
            }
        }
        Ok(())
    }
}
