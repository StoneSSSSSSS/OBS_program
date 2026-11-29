//! The comparison prompt owns its preview and never waits for media decoding.

use super::{filename, relink_description, PendingRelink};
use cv_core::editor::{AssetInfo, AssetKind};
use eframe::egui;
use std::{
    fs,
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant, SystemTime},
};

const PICTURE_EDGE: u32 = 320;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_DECODERS: usize = 2;
static ACTIVE_DECODERS: parking_lot::Mutex<usize> = parking_lot::const_mutex(0);

struct DecodeSlot;

impl DecodeSlot {
    fn reserve() -> Option<Self> {
        let mut active = ACTIVE_DECODERS.lock();
        if *active >= MAX_DECODERS { return None; }
        *active += 1;
        Some(Self)
    }
}

impl Drop for DecodeSlot {
    fn drop(&mut self) {
        *ACTIVE_DECODERS.lock() -= 1;
    }
}

pub(super) enum Picture {
    Audio,
    Loading { result: Receiver<Option<egui::ColorImage>>, deadline: Instant },
    Ready(egui::TextureHandle),
    Unavailable,
}

impl Picture {
    pub(super) fn start(ctx: &egui::Context, path: &Path, info: AssetInfo) -> Self {
        if info.kind == AssetKind::Audio { return Self::Audio; }
        let Some(slot) = DecodeSlot::reserve() else { return Self::Unavailable; };
        let path = path.to_owned();
        let wake = ctx.clone();
        let (send, result) = mpsc::channel();
        let started = std::thread::Builder::new().name("clipvault-relink-picture".into()).spawn(move || {
            let _slot = slot;
            let _ = send.send(candidate_image(&path, info));
            wake.request_repaint();
        });
        if started.is_err() { return Self::Unavailable; }
        Self::Loading { result, deadline: Instant::now() + PICTURE_TIMEOUT }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Self::Loading { result, deadline } = self else { return; };
        let result = match result.try_recv() {
            Ok(image) => image,
            Err(TryRecvError::Empty) => {
                if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                    ctx.request_repaint_after(remaining);
                    return;
                }
                None
            }
            Err(TryRecvError::Disconnected) => None,
        };
        *self = match result {
            Some(image) => Self::Ready(ctx.load_texture("editor-relink-picture", image, egui::TextureOptions::LINEAR)),
            None => Self::Unavailable,
        };
    }

    fn show(&self, ui: &mut egui::Ui) {
        if matches!(self, Self::Audio) {
            ui.small("Audio only");
            return;
        }
        let (space, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width().min(216.0), 104.0), egui::Sense::hover(),
        );
        ui.painter().rect_filled(space, 4.0, crate::theme::BG);
        if let Self::Ready(texture) = self {
            let size = picture_size(texture.size_vec2(), space.size());
            let rect = egui::Rect::from_center_size(space.center(), size);
            ui.put(rect, egui::Image::new(texture).fit_to_exact_size(size)
                .alt_text("Picture from the proposed replacement"));
        } else {
            let label = if matches!(self, Self::Loading { .. }) {
                "Loading replacement picture…"
            } else {
                "Picture unavailable. Compare the file details."
            };
            ui.put(space.shrink(8.0), egui::Label::new(label).wrap().halign(egui::Align::Center));
        }
    }
}

fn version(path: &Path) -> Option<(u64, SystemTime, Option<SystemTime>)> {
    let metadata = fs::metadata(path).ok()?;
    metadata.is_file().then_some((metadata.len(), metadata.modified().ok()?, metadata.created().ok()))
}

fn candidate_image(path: &Path, info: AssetInfo) -> Option<egui::ColorImage> {
    let before = version(path)?;
    let image = cv_media::editor::source_thumbnail(path, info, PICTURE_EDGE).ok()?;
    if version(path) != Some(before) { return None; }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize], image.as_raw(),
    ))
}

fn picture_size(source: egui::Vec2, bounds: egui::Vec2) -> egui::Vec2 {
    let scale = (bounds.x / source.x).min(bounds.y / source.y).min(1.0);
    source * scale
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Accept,
    Retry,
    Cancel,
}

pub(super) fn show(ctx: &egui::Context, pending: &mut PendingRelink, original: AssetInfo) -> Option<Decision> {
    pending.picture.poll(ctx);
    let available = ctx.content_rect().size();
    let width = (available.x - 40.0).clamp(160.0, 395.0);
    let modal = egui::Modal::new(egui::Id::unique("editor-duplicate-relink")).show(ctx, |ui| {
        ui.set_width(width);
        ui.heading(if pending.already_used { "Replacement already in use" } else { "Check this replacement" });
        // Reserve the wrapped action buttons before laying out scrollable details.
        let button_row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
        let footer_height = button_row * if width >= 260.0 { 2.0 } else { 3.0 };
        let details_height = (available.y - ui.min_size().y - footer_height - 36.0).max(24.0);
        egui::ScrollArea::vertical().id_salt("relink-details")
            .max_height(details_height).min_scrolled_height(0.0)
            .auto_shrink([false, true]).show(ui, |ui| {
                for (label, path, info) in [
                    ("Original source", &pending.original, original),
                    ("Replacement file", &pending.replacement.path, pending.replacement.info),
                ] {
                    ui.label(label);
                    ui.add(egui::Label::new(egui::RichText::new(filename(path)).strong()).wrap())
                        .on_hover_text(path.display().to_string());
                    ui.small(relink_description(info));
                }
                pending.picture.show(ui);
                if pending.already_used {
                    ui.label("The replacement already serves another Media Bin item.");
                } else {
                    ui.label("The filename or media properties differ. Check that this is the intended source.");
                }
            });
        ui.separator();
        let mut decision = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Choose Another File…").clicked() { decision = Some(Decision::Retry); }
            if ui.button("Cancel").clicked() { decision = Some(Decision::Cancel); }
            let accept = if pending.already_used { "Use for Both" } else { "Use Replacement" };
            if ui.button(accept).clicked() { decision = Some(Decision::Accept); }
        });
        decision
    });
    modal.inner.or_else(|| modal.should_close().then_some(Decision::Cancel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::workbench::RelinkReplacement;
    use cv_core::editor::TICKS_PER_SECOND;

    fn video() -> AssetInfo {
        AssetInfo {
            kind: AssetKind::Video, fps_milli: Some(25_000), duration: 2 * TICKS_PER_SECOND,
            width: 640, height: 360,
        }
    }

    #[test]
    fn switching_choices_drops_the_previous_result_and_keeps_the_current_picture() {
        let context = egui::Context::default();
        let (previous, abandoned) = mpsc::channel();
        let (current, result) = mpsc::channel();
        let mut picture = Picture::Loading { result: abandoned, deadline: Instant::now() + PICTURE_TIMEOUT };
        picture.poll(&context);
        assert!(matches!(picture, Picture::Loading { .. }));
        picture = Picture::Loading { result, deadline: Instant::now() + PICTURE_TIMEOUT };
        let pixels = egui::ColorImage::filled([32, 16], egui::Color32::GREEN);
        assert!(previous.send(Some(pixels.clone())).is_err());
        current.send(Some(pixels)).unwrap();
        picture.poll(&context);
        let Picture::Ready(texture) = picture else { panic!("the current picture did not arrive"); };
        assert_eq!(texture.size(), [32, 16]);
    }

    #[test]
    fn stalled_and_unreadable_pictures_fall_back_and_audio_needs_no_worker() {
        let context = egui::Context::default();
        let (_pending, result) = mpsc::channel();
        let mut picture = Picture::Loading { result, deadline: Instant::now() - Duration::from_secs(1) };
        picture.poll(&context);
        assert!(matches!(picture, Picture::Unavailable));
        assert!(candidate_image(Path::new(""), video()).is_none());
        let audio = AssetInfo { kind: AssetKind::Audio, width: 0, height: 0, fps_milli: None, ..video() };
        assert!(matches!(Picture::start(&context, Path::new("unopened.wav"), audio), Picture::Audio));
    }

    #[test]
    fn accepting_a_relink_does_not_wait_for_its_picture() -> anyhow::Result<()> {
        let context = egui::Context::default();
        let mut editor = super::super::Workbench::default();
        let candidate = std::path::absolute("chosen.mp4")?;
        let id = editor.history.project.import("missing.mp4".into(), video())?;
        let original = editor.history.project.asset(id).unwrap().path.clone();
        editor.history.project.append(id)?;
        let (picture, result) = mpsc::channel();
        editor.pending_relink = Some(PendingRelink {
            already_used: false, id, original,
            replacement: RelinkReplacement { path: candidate.clone(), info: video(), aliases: Vec::new() },
            picture: Picture::Loading { result, deadline: Instant::now() + PICTURE_TIMEOUT },
        });

        editor.confirm_relink(&context);

        assert!(editor.pending_relink.is_none());
        assert_eq!(editor.history.project.asset(id).unwrap().path, candidate);
        assert!(picture.send(None).is_err());
        Ok(())
    }

    #[test]
    fn short_narrow_comparison_keeps_all_actions_reachable_while_loading() {
        let context = egui::Context::default();
        crate::theme::install_fonts(&context);
        crate::theme::apply(&context, egui::Color32::LIGHT_BLUE, 1.0);
        let (_pending, result) = mpsc::channel();
        let mut comparison = PendingRelink {
            already_used: false, id: 1,
            original: format!("{} original.mp4", "Long former name ".repeat(22)).into(),
            replacement: RelinkReplacement {
                path: format!("{} proposed.mp4", "Long replacement name ".repeat(22)).into(),
                info: video(), aliases: Vec::new(),
            },
            picture: Picture::Loading { result, deadline: Instant::now() + PICTURE_TIMEOUT },
        };
        for (width, height) in [(360.0, 500.0), (300.0, 245.0)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            let raw_input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut shapes = Vec::new();
            for _ in 0..4 {
                let mut output = context.run_ui(raw_input.clone(), |_| {
                    assert_eq!(show(&context, &mut comparison, video()), None);
                });
                output.textures_delta.clear();
                shapes = output.shapes;
            }
            for name in ["Choose Another File…", "Cancel", "Use Replacement"] {
                assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == name && screen.intersect(shape.clip_rect)
                        .contains_rect(text.visual_bounding_rect()))), "missing {name} at {width}×{height}");
            }
        }
        let bounds = egui::vec2(216.0, 104.0);
        assert_eq!(picture_size(egui::vec2(320.0, 160.0), bounds), egui::vec2(208.0, 104.0));
        assert_eq!(picture_size(egui::vec2(160.0, 320.0), bounds), egui::vec2(52.0, 104.0));
    }
}
