use anyhow::{ensure, Result};
use cv_core::editor::Canvas;
use image::RgbaImage;
use std::{mem::size_of, ptr::null_mut};
use windows::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HANDLE, RECT},
        Graphics::Gdi::*,
    },
};

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    font: HFONT,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.bitmap);
        }
    }
}

struct Measurement {
    font_size: i32,
    height: i32,
    fits: bool,
}

impl Surface {
    fn measure(&mut self, text: &mut [u16], size: i32, width: i32, height: i32, flags: DRAW_TEXT_FORMAT) -> Result<Measurement> {
        let font = unsafe {
            CreateFontW(
                -size, 0, 0, 0, FW_BOLD.0 as i32, 0, 0, 0,
                DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32, ANTIALIASED_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32, w!("Segoe UI"),
            )
        };
        ensure!(!font.is_invalid(), "Cannot create the title card font");
        let margin = width / 12;
        let mut bounds = RECT { left: margin, top: 0, right: width - margin, bottom: 0 };
        let lines = unsafe {
            SelectObject(self.dc, font);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
            self.font = font;
            DrawTextW(self.dc, text, &mut bounds, flags | DT_CALCRECT)
        };
        Ok(Measurement { font_size: size, height: lines, fits: lines <= height * 4 / 5 && bounds.right <= width - margin })
    }
}

pub(super) fn draw(canvas: Canvas, text: &str) -> Result<RgbaImage> {
    draw_sized(canvas, text, ((canvas.width.min(canvas.height) / 10) as i32).max(12))
}

pub(super) fn draw_overlay(canvas: Canvas, text: &str, initial_font: i32, scale_percent: u8) -> Result<RgbaImage> {
    draw_text(canvas, text, initial_font, Some(scale_percent))
}

fn draw_sized(canvas: Canvas, text: &str, initial_font: i32) -> Result<RgbaImage> {
    draw_text(canvas, text, initial_font, None)
}

fn draw_text(canvas: Canvas, text: &str, initial_font: i32, overlay_scale: Option<u8>) -> Result<RgbaImage> {
    let width = canvas.width as i32;
    let height = canvas.height as i32;
    let mut text: Vec<u16> = text.encode_utf16().collect();
    let mut surface = Surface {
        dc: unsafe { CreateCompatibleDC(HDC::default()) },
        bitmap: HBITMAP::default(),
        font: HFONT::default(),
    };
    ensure!(!surface.dc.is_invalid(), "Cannot create the title card surface");
    let mut pixels = null_mut();
    let bitmap = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    surface.bitmap = unsafe { CreateDIBSection(surface.dc, &bitmap, DIB_RGB_COLORS, &mut pixels, HANDLE::default(), 0) }?;
    let pixels = pixels.cast::<u8>();
    let len = canvas.width as usize * canvas.height as usize * 4;
    unsafe { std::ptr::write_bytes(pixels, 0, len) };
    let flags = DT_CENTER | DT_EDITCONTROL | DT_NOPREFIX | DT_WORDBREAK;
    let margin = width / 12;
    unsafe {
        SelectObject(surface.dc, surface.bitmap);
        SetBkMode(surface.dc, TRANSPARENT);
        SetTextColor(surface.dc, COLORREF(0x00ff_ffff));
    }
    let mut measure = |size| surface.measure(&mut text, size, width, height, flags);
    let mut chosen = measure(initial_font)?;
    let min_font = if overlay_scale.is_some() { 1 } else { 12 };
    // Keep the legacy preset fit down to 12px. Very small overlays may need
    // to keep shrinking to fit the actual canvas.
    while !chosen.fits && chosen.font_size > min_font {
        let floor = if chosen.font_size > 12 { 12 } else { min_font };
        chosen = measure((chosen.font_size * 3 / 4).max(floor))?;
    }
    if let Some(scale) = overlay_scale.filter(|&scale| scale != 100) {
        // Fine adjustments are relative to the preset after wrapping and
        // fitting. If enlargement hits the limit, use the largest fit
        // rather than jumping below the old size.
        let desired_size = ((chosen.font_size * i32::from(scale) + 50) / 100).max(1);
        if desired_size != chosen.font_size {
            let desired = measure(desired_size)?;
            chosen = if desired.fits {
                desired
            } else {
                let mut low = if chosen.fits && desired_size > chosen.font_size { chosen.font_size } else { 1 };
                let mut high = desired_size;
                while high - low > 1 {
                    let test = (low + high) / 2;
                    if measure(test)?.fits { low = test; } else { high = test; }
                }
                measure(low)?
            };
        }
    }
    let top = ((height - chosen.height) / 2).max(height / 10);
    let mut target = RECT { left: margin, top, right: width - margin, bottom: height - height / 10 };
    let flags = if overlay_scale.is_some() && !chosen.fits { flags | DT_END_ELLIPSIS } else { flags };
    let drawn = unsafe { DrawTextW(surface.dc, &mut text, &mut target, flags) };
    ensure!(drawn > 0 || overlay_scale.is_some(), "Cannot draw the title card");
    unsafe { let _ = GdiFlush(); }
    let mut rgba = unsafe { std::slice::from_raw_parts(pixels, len) }.to_vec();
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    RgbaImage::from_raw(canvas.width, canvas.height, rgba).ok_or_else(|| anyhow::anyhow!("Invalid title card dimensions"))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_legacy_presets_still_draw_the_same_gdi_pixels() -> Result<()> {
        for (width, height, font) in [(1126, 302, 55), (1126, 129, 32), (422, 537, 86)] {
            let canvas = Canvas { width, height, fps: 25 };
            let text = "Première projection\nMeet at the café";
            assert_eq!(draw_overlay(canvas, text, font, 100)?, draw_sized(canvas, text, font)?);
        }
        Ok(())
    }
}
