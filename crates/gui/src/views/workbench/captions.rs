use super::{precise_clock, seconds, ticks, Workbench};
use crate::qa_driver;
use cv_core::editor::{
    Caption, CaptionPosition, CaptionRun, CaptionSize, Id, OverlayStyle, Project, Span, TitleBacking,
    TitlePosition, TitleSize, CAPTION_INSET_PERCENT, TITLE_PADDING_PERCENT, TITLE_SCALE_PERCENT,
};
use eframe::egui;
use std::{ops::RangeInclusive, path::PathBuf};

#[derive(Default)]
pub(super) struct Captions {
    pub(super) open: bool,
    was_open: bool,
    readout: Option<(u64, CaptionRun, String)>,
    selected: Option<Id>,
    overlay: Option<OverlayStyle>,
    text: String,
    start: f64,
    end: f64,
    message: String,
}

impl Captions {
    pub(super) fn readout(&mut self, ui: &mut egui::Ui, project: &Project, revision: u64, at: u64) {
        if !self.readout.as_ref().is_some_and(|(rev, run, _)|
            *rev == revision && run.range.start <= at && at < run.range.end)
        {
            let run = project.caption_run_at(at);
            let line = run.text.lines().collect::<Vec<_>>().join("  ·  ");
            self.readout = Some((revision, run, line));
        }
        if let Some((_, run, line)) = &self.readout {
            ui.horizontal(|ui| {
                ui.label(crate::theme::small("Caption"));
                let display = if line.is_empty() { "—" } else { line.as_str() };
                ui.add(egui::Label::new(display).truncate()).on_hover_text(&run.text);
            });
        }
    }

    pub(super) fn open_cue(&mut self, cue: &Caption) {
        self.select(cue);
        self.open = true;
        self.was_open = true;
    }

    fn select(&mut self, cue: &Caption) {
        self.selected = Some(cue.id);
        self.overlay = cue.overlay;
        self.text.clone_from(&cue.text);
        self.start = seconds(cue.range.start);
        self.end = seconds(cue.range.end);
        self.message.clear();
    }

    fn new_at(&mut self, tick: u64) {
        self.selected = None;
        self.overlay = None;
        self.text.clear();
        self.start = seconds(tick);
        self.end = self.start + 2.0;
        self.message.clear();
    }
}

pub(super) fn overlay_style(ui: &mut egui::Ui, style: &mut OverlayStyle) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Title position");
        for (value, label) in [(TitlePosition::Top, "Top"), (TitlePosition::Center, "Center"), (TitlePosition::Bottom, "Bottom")] {
            ui.selectable_value(&mut style.position, value, label);
        }
        egui::ComboBox::from_id_salt("title-backing")
            .width(86.0)
            .selected_text(match style.backing {
                TitleBacking::Black => "Black backing",
                TitleBacking::None => "No backing",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut style.backing, TitleBacking::Black, "Black backing");
                ui.selectable_value(&mut style.backing, TitleBacking::None, "No backing");
            });
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Type size");
        for (value, label) in [(TitleSize::Small, "Small"), (TitleSize::Medium, "Medium"), (TitleSize::Large, "Large")] {
            ui.selectable_value(&mut style.size, value, label);
        }
        ui.separator();
        ui.label("Scale").on_hover_text("Fine adjustment from 50% to 175% of the fitted preset. The text still fits the picture.");
        ui.add(percent(&mut style.scale_percent, TITLE_SCALE_PERCENT));
    });
    if style.backing == TitleBacking::Black {
        ui.horizontal(|ui| {
            ui.label("Extra padding").on_hover_text("Add room inside the black backing, from 0% to 6% of the canvas height.");
            ui.add(percent(&mut style.extra_padding_percent, TITLE_PADDING_PERCENT));
        });
    }
}

fn percent(value: &mut u8, range: RangeInclusive<u8>) -> egui::DragValue<'_> {
    egui::DragValue::new(value).range(range).speed(0.5).suffix("%")
}

fn exact_seconds(ui: &mut egui::Ui, value: &mut f64) {
    ui.add(egui::DragValue::new(value).range(0.0..=i64::MAX as f64 / 1e7).speed(0.04)
        .suffix(" s").custom_parser(super::parse_time).custom_formatter(|value, _| {
            format!("{value:.7}").trim_end_matches('0').trim_end_matches('.').to_owned()
        }))
        .on_hover_text("Click to type. Ctrl+A selects the whole time.");
}

enum Action {
    Apply,
    Remove,
    Import(PathBuf),
    Export(PathBuf),
    Go(u64),
    Help,
    Position(CaptionPosition),
    Size(CaptionSize),
    Inset(u8),
}

impl Workbench {
    pub(super) fn caption_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        self.caption_window_with(ctx, |saving| {
            let dialog = rfd::FileDialog::new().set_parent(frame).add_filter("SubRip subtitles", &["srt"]);
            if saving {
                qa_driver::save_file(|| dialog.set_file_name("Subtitles.srt").save_file())
            } else {
                qa_driver::pick_file(|| dialog.pick_file())
            }
        });
    }

    fn caption_window_with(&mut self, ctx: &egui::Context, choose_srt: impl Fn(bool) -> Option<PathBuf>) {
        if !self.captions.open {
            self.captions.was_open = false;
            return;
        }
        let mut state = std::mem::take(&mut self.captions);
        if !state.was_open {
            self.pause();
            state.new_at(self.playhead);
            state.was_open = true;
        }
        let mut open = true;
        let mut action = None;
        let size = ctx.viewport_rect().size();
        let project = &self.history.project;
        egui::Window::new(if project.captions.iter().any(|cue| cue.overlay.is_some()) { "Captions and titles" } else { "Captions" }).id(egui::Id::unique("editor-caption-window"))
            .open(&mut open).collapsible(false).default_width(460.0_f32.min(size.x * 0.83))
            .default_height(495.0_f32.min((size.y - 60.0).max(170.0)))
            .max_width((size.x - 24.0).max(150.0)).max_height((size.y - 60.0).max(170.0))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("New at Playhead").clicked() { state.new_at(self.playhead); }
                    if ui.button("Import SRT…").clicked() {
                        if let Some(path) = choose_srt(false) { action = Some(Action::Import(path)); }
                    }
                    if ui.add_enabled(project.captions.iter().any(|cue| cue.overlay.is_none()), egui::Button::new("Export SRT…")).clicked() {
                        if let Some(path) = choose_srt(true) { action = Some(Action::Export(path)); }
                    }
                });
                let valid = !state.text.trim().is_empty() && ticks(state.end) > ticks(state.start);
                ui.horizontal_wrapped(|ui| {
                    let label = if state.overlay.is_some() { "Save Title" } else if state.selected.is_some() { "Save Caption" } else { "Add Caption" };
                    if ui.add_enabled(valid, egui::Button::new(label)).clicked() { action = Some(Action::Apply); }
                    if ui.add_enabled(state.selected.is_some(), egui::Button::new(if state.overlay.is_some() { "Remove Title" } else { "Remove Caption" })).clicked() { action = Some(Action::Remove); }
                    if ui.small_button("Caption help").on_hover_text("Open the subtitle guide. Return with Workbench to continue editing.").clicked() {
                        action = Some(Action::Help);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Start");
                    exact_seconds(ui, &mut state.start);
                    ui.label("End (exclusive)");
                    exact_seconds(ui, &mut state.end);
                });
                if let Some(style) = &mut state.overlay {
                    overlay_style(ui, style);
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Position");
                        for (position, label) in [(CaptionPosition::Bottom, "Bottom"), (CaptionPosition::Top, "Top")] {
                            if ui.selectable_label(project.caption_position == position, label).clicked()
                                && position != project.caption_position { action = Some(Action::Position(position)); }
                        }
                        ui.separator();
                        ui.label("Size").on_hover_text("Applies to all subtitles in the preview and MP4.");
                        for (size, label) in [(CaptionSize::Standard, "Standard"), (CaptionSize::Large, "Large")] {
                            if ui.selectable_label(project.caption_size == size, label).clicked()
                                && size != project.caption_size
                            {
                                action = Some(Action::Size(size));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Inset").on_hover_text("Distance from the selected picture edge, from 0% to 25% of canvas height.");
                        let mut inset = project.caption_inset_percent;
                        if ui.add(percent(&mut inset, CAPTION_INSET_PERCENT)).changed() && inset != project.caption_inset_percent {
                            action = Some(Action::Inset(inset));
                        }
                    });
                }
                egui::ScrollArea::vertical().id_salt("editor-caption-fields")
                    .auto_shrink([false, true]).show(ui, |ui| {
                        if !project.captions.is_empty() {
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().id_salt("editor-caption-list").max_height(130.0).show(ui, |ui| {
                                let mut cues = project.captions.iter().collect::<Vec<_>>();
                                cues.sort_by_key(|cue| (cue.range.start, cue.id));
                                for cue in cues {
                                    let kind = if cue.overlay.is_some() { "Title · " } else { "" };
                                    let name = format!("{}   {kind}{}", precise_clock(cue.range.start), cue.text.lines().next().unwrap_or(""));
                                    if ui.add(egui::Button::selectable(state.selected == Some(cue.id), name).truncate()).clicked() {
                                        state.select(cue);
                                        action = Some(Action::Go(cue.range.start));
                                    }
                                }
                            });
                        }
                        ui.separator();
                        ui.label(if state.overlay.is_some() { "Title text" } else { "Caption text" });
                        ui.add(egui::TextEdit::multiline(&mut state.text).desired_width(f32::INFINITY).desired_rows(2));
                        if let Some(style) = state.overlay {
                            let range = Span { start: ticks(state.start), end: ticks(state.end) };
                            self.title_monitor.show(ui, project, self.revision, &state.text,
                                super::title_monitor::Placement::Over { id: state.selected, style, range });
                        }
                        if state.end <= state.start { ui.label("Set the end after the start."); }
                        if !state.message.is_empty() { ui.add(egui::Label::new(&state.message).wrap()); }
                    });
            });
        state.open = open;
        match action {
            Some(Action::Apply) => {
                let range = Span { start: ticks(state.start), end: ticks(state.end) };
                let text = state.text.trim().to_string();
                let result = self.history.edit(|project| {
                    if let Some(id) = state.selected {
                        let cue = project.captions.iter_mut().find(|cue| cue.id == id).ok_or_else(|| anyhow::anyhow!("The selected cue was removed."))?;
                        cue.range = range;
                        cue.text = text;
                        cue.overlay = state.overlay;
                        Ok(id)
                    } else { project.caption(text, range) }
                });
                match result {
                    Ok(id) => { state.selected = Some(id); state.message = if state.overlay.is_some() { "Title saved." } else { "Caption saved." }.into(); self.changed(ctx); self.seek(range.start, ctx); }
                    Err(error) => state.message = format!("{error:#}"),
                }
            }
            Some(Action::Remove) => if let Some(id) = state.selected {
                match self.history.edit(|project| project.remove(id)) {
                    Ok(()) => { state.new_at(self.playhead); self.changed(ctx); }
                    Err(error) => state.message = format!("{error:#}"),
                }
            },
            Some(Action::Import(path)) => match self.history.edit(|project| project.import_srt(&path)) {
                Ok(count) => { state.message = format!("Imported {count} captions."); self.changed(ctx); }
                Err(error) => state.message = format!("{error:#}"),
            },
            Some(Action::Export(path)) => match self.history.project.export_srt(&path) {
                Ok(()) => state.message = format!("Saved {}", path.display()),
                Err(error) => state.message = format!("{error:#}"),
            },
            Some(Action::Go(tick)) => self.seek(tick, ctx),
            Some(Action::Help) => { self.wiki.open_caption_guide(); self.tab = super::Tab::Wiki; }
            Some(Action::Position(position)) => { self.change(ctx, |p| { p.caption_position = position; Ok(()) }); }
            Some(Action::Size(size)) => { self.change(ctx, |p| { p.caption_size = size; Ok(()) }); }
            Some(Action::Inset(inset)) => { self.change(ctx, |p| { p.caption_inset_percent = inset; Ok(()) }); }
            None => {}
        }
        self.captions = state;
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_window_keeps_timing_and_typography_visible_ahead_of_many_cues() {
        for size in [egui::vec2(1180.0, 740.0), egui::vec2(688.0, 500.0)] {
            let context = egui::Context::default();
            let mut editor = Workbench::default();
            for index in 0..10 {
                let title = format!("Overlay {index}");
                let start = index * 4_000_000;
                editor.history.project.timed_text(title, Span { start, end: start + 12_000_000 }, Some(OverlayStyle::default())).unwrap();
            }
            let selected = editor.history.project.captions[0].clone();
            editor.captions.open_cue(&selected);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut shapes = Vec::new();
            for _ in 0..3 {
                let mut output = context.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    editor.caption_window_with(ui.ctx(), |_| None);
                });
                output.textures_delta.clear();
                shapes = output.shapes;
            }
            let visible = |name: &str| {
                shapes.iter().find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return None; };
                    let rect = text.visual_bounding_rect();
                    (text.galley.text() == name && screen.contains_rect(rect) && shape.clip_rect.contains_rect(rect))
                        .then_some(rect.top())
                }).unwrap_or_else(|| panic!("{name} is missing or clipped at {size:?}"))
            };
            let list_top = visible("00:00.000   Title · Overlay 0");
            for name in ["Start", "End (exclusive)", "Type size", "Scale", "Extra padding"] {
                assert!(visible(name) < list_top, "{name} is below the cue list at {size:?}");
            }
        }
    }
}
