//! A paused frame of a draft title, composed by the normal native preview renderer.
use super::{availability::Availability, preview::Preview};
use crate::theme;
use cv_core::editor::{frame_tick, last_frame, Id, OverlayStyle, Project, Span, TICKS_PER_SECOND};
use eframe::egui::{self, Sense, Ui};
use std::time::{Duration, Instant};

const TYPING_DELAY: Duration = Duration::from_millis(110);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Placement {
    Card,
    Over { id: Option<Id>, style: OverlayStyle, range: Span },
}

#[derive(Default)]
pub(super) struct TitleMonitor {
    requested: Option<(u64, Placement, String)>,
    ready_at: Option<Instant>,
    scene: Option<(Project, u64)>,
    revision: u64,
    error: Option<String>,
    preview: Preview,
    availability: Availability,
}

impl TitleMonitor {
    pub(super) fn clear(&mut self) {
        if self.requested.take().is_some() {
            self.ready_at = None;
            self.scene = None;
            self.error = None;
            self.preview.reset();
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, source: &Project, revision: u64, text: &str, placement: Placement) {
        self.show_with_picture_limit(ui, source, revision, text, placement, f32::INFINITY);
    }

    pub(super) fn show_with_picture_limit(
        &mut self, ui: &mut Ui, source: &Project, revision: u64, text: &str, placement: Placement, picture_limit: f32,
    ) {
        ui.strong("Title preview");
        if text.trim().is_empty() {
            self.clear();
            ui.label("Enter text to preview the title.");
            return;
        }
        if !self.requested.as_ref().is_some_and(|(r, p, t)| *r == revision && *p == placement && t == text) {
            self.requested = Some((revision, placement, text.into()));
            self.ready_at = Some(Instant::now() + TYPING_DELAY);
            self.error = None;
        }
        if let Some(deadline) = self.ready_at {
            if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                ui.ctx().request_repaint_after(wait);
            } else {
                self.ready_at = None;
                self.preview.invalidate(ui.ctx());
                self.revision = self.revision.wrapping_add(1);
                match draft_scene(source, text, placement) {
                    Ok(scene) => self.scene = Some(scene),
                    Err(error) => { self.scene = None; self.error = Some(error.to_string()); }
                }
            }
        }
        let width = ui.available_width().max(1.0);
        let canvas = source.canvas;
        let screen = ui.ctx().content_rect();
        let limit = if screen.width() < 740.0 { (screen.height() * 0.24).clamp(60.0, 160.0) }
            else { (screen.height() * 0.34).clamp(80.0, 255.0) };
        let height = (width * canvas.height as f32 / canvas.width.max(1) as f32)
            .min(limit.min(picture_limit)).max(44.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
        if let Some((scene, at)) = &mut self.scene {
            self.preview.poll(ui.ctx(), scene, self.revision, at, &mut self.availability);
            self.preview.picture(ui, rect, scene, theme::TEXT, self.revision, *at);
        } else {
            ui.painter().rect_filled(rect, 4.0, egui::Color32::BLACK);
        }
        if let Some(error) = &self.error {
            ui.label(error);
        } else if self.ready_at.is_some() {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Updating title…",
                egui::FontId::proportional(12.0), egui::Color32::WHITE);
        }
    }
}

fn draft_scene(source: &Project, text: &str, placement: Placement) -> anyhow::Result<(Project, u64)> {
    match placement {
        Placement::Card => {
            let mut scene = Project::default();
            scene.canvas = source.canvas;
            scene.title(text.into(), TICKS_PER_SECOND)?;
            Ok((scene, 0))
        }
        Placement::Over { id, style, range } => {
            anyhow::ensure!(range.end > range.start, "Set the end after the start to preview this title.");
            let mut scene = source.clone();
            if let Some(id) = id {
                let cue = scene.captions.iter_mut().find(|cue| cue.id == id)
                    .ok_or_else(|| anyhow::anyhow!("The selected title was removed."))?;
                cue.text = text.into();
                cue.overlay = Some(style);
                cue.range = range;
            } else {
                scene.timed_text(text.into(), range, Some(style))?;
            }
            let fps = scene.canvas.fps;
            let first = last_frame(range.start, fps).map_or(0, |index| index + 1);
            let at = frame_tick(first, fps);
            anyhow::ensure!(at < range.end, "This title is shorter than the time to the next picture.");
            Ok((scene, at))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_core::editor::{Canvas, TitleBacking, TitlePosition, TitleSize};

    #[test]
    fn live_title_pixels_match_the_same_saved_edit_before_applying() -> anyhow::Result<()> {
        let mut source = Project::default();
        source.canvas = Canvas { width: 320, height: 192, fps: 25 };
        source.color([55, 85, 142], 3 * TICKS_PER_SECOND)?;
        let range = Span { start: 0, end: 2 * TICKS_PER_SECOND };
        let label = "A second line\nshows the wrap";
        let style = OverlayStyle { backing: TitleBacking::None, ..Default::default() };
        let placement = Placement::Over { id: None, style, range };
        let mut applied = source.clone();
        applied.timed_text(label.into(), range, Some(style))?;
        let expected = cv_media::editor::thumbnail(&applied, 0, 640, 384)?;
        let expected = egui::ColorImage::from_rgba_unmultiplied([640, 384], expected.as_raw());
        let ctx = egui::Context::default();
        let mut monitor = TitleMonitor::default();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| monitor.show(ui, &source, 4, label, placement));
            let equal = out.textures_delta.set.iter().flat_map(|(_, updates)| updates.iter()).any(|update| {
                let egui::ImageData::Color(image) = &update.image;
                image.size == expected.size && image.pixels == expected.pixels
            });
            out.textures_delta.clear();
            if equal { break; }
            anyhow::ensure!(Instant::now() < deadline, "draft picture did not match the applied title");
            std::thread::sleep(Duration::from_millis(16));
        }
        let rendered = monitor.revision;
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| monitor.show(ui, &source, 4, label, placement));
            out.textures_delta.clear();
        }
        assert_eq!(monitor.revision, rendered, "an idle title must reuse the rendered frame");
        assert!(source.captions.is_empty());
        monitor.clear();
        assert!(monitor.scene.is_none());
        Ok(())
    }

    #[test]
    fn title_monitor_preserves_picture_caption_order_and_original_history() -> anyhow::Result<()> {
        let mut source = Project::default();
        source.canvas = Canvas { width: 640, height: 360, fps: 25 };
        source.color([60, 35, 85], 2 * TICKS_PER_SECOND)?;
        let range = Span { start: TICKS_PER_SECOND / 2 + 100, end: TICKS_PER_SECOND };
        let id = source.timed_text("Old".into(), range, Some(Default::default()))?;
        source.caption("Subtitle".into(), range)?;
        let original = source.clone();
        let style = OverlayStyle { position: TitlePosition::Top, size: TitleSize::Large, backing: TitleBacking::None, ..Default::default() };
        let (draft, at) = draft_scene(&source, "New\nheading", Placement::Over { id: Some(id), style, range })?;
        assert_eq!(at, frame_tick(13, 25));
        assert_eq!(draft.captions.len(), 2);
        assert_eq!(draft.captions[0].id, id);
        assert_eq!(draft.captions[0].text, "New\nheading");
        assert_eq!(draft.captions[0].overlay, Some(style));
        assert_eq!(draft.captions[1], source.captions[1]);
        let (added, _) = draft_scene(&source, "Another", Placement::Over { id: None, style, range })?;
        assert_eq!(added.captions.len(), 3);
        assert_eq!(added.shots, source.shots);
        let (card, at) = draft_scene(&source, "Only title", Placement::Card)?;
        assert_eq!(at, 0);
        assert_eq!(card.canvas, source.canvas);
        assert_eq!(card.shots.len(), 1);
        assert!(card.captions.is_empty());
        assert_eq!(source, original);
        Ok(())
    }
}
