use crate::theme;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Ui};

pub(in crate::views::workbench) const RAIL_WIDTH: f32 = 51.0;
pub(in crate::views::workbench) const MINI_WIDTH: f32 = 15.0;
const FLOOR: f32 = -60.0;

pub(super) fn draw(ui: &Ui, rect: Rect, peak: [f32; 2], mini: bool) {
    let db = peak.map(|sample| 20.0 * sample.log10());
    let response = ui.interact(rect, ui.id().with("editor-mix-meter"), Sense::hover());
    response.on_hover_ui_at_pointer(|ui| {
        let level = |db: f32| if db.is_finite() { format!("{db:.1}") } else { "−∞".into() };
        ui.label(format!("Stereo mix peak (dBFS)\nL {}   R {}", level(db[0]), level(db[1])));
    });

    let painter = ui.painter_at(rect);
    let tracks_top = rect.top() + if mini { 2.0 } else { 20.0 };
    let tracks_bottom = rect.bottom() - if mini { 2.0 } else { 18.0 };
    if !mini {
        let label = FontId::proportional(10.0);
        painter.text(egui::pos2(rect.left() + 11.0, rect.top() + 4.0), Align2::LEFT_TOP,
            "Mix", label.clone(), theme::TEXT);
        for (at, value) in [(tracks_top, "0"), (tracks_bottom, "−60")] {
            painter.text(egui::pos2(rect.right() - 1.0, at), Align2::RIGHT_CENTER,
                value, label.clone(), theme::TEXT_DIM);
        }
    }
    for (channel, (db, name)) in db.into_iter().zip(["L", "R"]).enumerate() {
        let left = rect.left() + if mini { 1.0 + channel as f32 * 7.0 } else { 6.0 + channel as f32 * 12.0 };
        let width = if mini { 5.0 } else { 8.0 };
        let track = Rect::from_min_max(egui::pos2(left, tracks_top), egui::pos2(left + width, tracks_bottom));
        let level_y = |db: f32| track.bottom() - track.height() * ((db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
        painter.rect_filled(track, 2.0, theme::SURFACE3);
        let top = level_y(db);
        for (lo, hi, color) in [
            (FLOOR, -6.0, Color32::from_rgb(73, 190, 132)),
            (-6.0, -1.0, Color32::from_rgb(231, 173, 81)),
            (-1.0, 0.0, Color32::from_rgb(231, 92, 92)),
        ] {
            let bottom = level_y(lo);
            let top = top.max(level_y(hi));
            if top < bottom {
                painter.rect_filled(Rect::from_min_max(egui::pos2(left, top),
                    egui::pos2(left + width, bottom)), 0.0, color);
            }
        }
        if !mini {
            painter.text(track.center_bottom() + egui::vec2(0.0, 3.0), Align2::CENTER_TOP,
                name, FontId::proportional(10.0), theme::TEXT_DIM);
        }
    }
}
