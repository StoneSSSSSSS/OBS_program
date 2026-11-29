use super::{precise_clock, seconds, ticks, Workbench};
use crate::qa_driver;
use cv_core::editor::{
    Caption, CaptionPosition, CaptionRun, CaptionSize, Id, OverlayStyle, Project, Span, TitleBacking,
    TitlePosition, TitleSize, CAPTION_INSET_PERCENT, TICKS_PER_SECOND, TITLE_PADDING_PERCENT,
    TITLE_SCALE_PERCENT,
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

#[derive(Clone, Copy)]
pub(super) enum ReadoutLayout {
    SingleLine,
    Compact,
}

pub(super) fn compact_readout_height(ui: &egui::Ui) -> f32 {
    ui.spacing().interact_size.y.max(30.0)
}

impl Captions {
    pub(super) fn readout(&mut self, ui: &mut egui::Ui, project: &Project, revision: u64, at: u64, layout: ReadoutLayout) {
        if !self.readout.as_ref().is_some_and(|(rev, run, _)|
            *rev == revision && run.range.start <= at && at < run.range.end)
        {
            let run = project.caption_run_at(at);
            let line = run.text.lines().collect::<Vec<_>>().join("  ·  ");
            self.readout = Some((revision, run, line));
        }
        if let Some((_, run, line)) = &self.readout {
            match layout {
                ReadoutLayout::SingleLine => {
                    ui.horizontal(|ui| {
                        ui.label(crate::theme::small("Caption"));
                        if line.is_empty() {
                            ui.label("—");
                        } else {
                            let response = ui.add(egui::Label::new(line).truncate().selectable(false).sense(egui::Sense::click()));
                            show_full_caption(response, &run.text);
                        }
                    });
                }
                ReadoutLayout::Compact => compact_readout(ui, &run.text),
            }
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

    fn next_caption_span(&self, project: &Project) -> Option<Span> {
        let selected = self.selected?;
        let start = project.captions.iter()
            .find(|cue| cue.id == selected && cue.overlay.is_none())?.range.end;
        let mut end = start.saturating_add(2 * TICKS_PER_SECOND).min(project.duration());
        for cue in &project.captions {
            if cue.overlay.is_none() && cue.range.end > start {
                end = end.min(cue.range.start);
            }
        }
        (start < end).then_some(Span { start, end })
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

fn compact_readout(ui: &mut egui::Ui, text: &str) {
    let height = compact_readout_height(ui);
    let active = !text.is_empty();
    let sense = if active { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), sense);
    let color = if active { crate::theme::TEXT } else { crate::theme::TEXT_DIM };
    let display = if active { text } else { "—" };
    let inner = rect.shrink2(egui::vec2(2.0, 0.0));
    let mut job = egui::text::LayoutJob::simple(display.into(), egui::FontId::proportional(13.0), color, inner.width());
    job.wrap.max_rows = 2;
    job.sections[0].format.line_height = Some(height / 2.0);
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    // Center the painted glyphs, including accents and descenders on the second line.
    let y = rect.center().y - galley.mesh_bounds.center().y;
    ui.painter_at(rect).galley(egui::pos2(inner.left(), y), galley, color);
    if active {
        if response.has_focus() {
            ui.painter_at(rect).rect_stroke(rect.shrink(0.5), 3.0,
                egui::Stroke::new(1.0, crate::theme::TEXT_DIM), egui::StrokeKind::Inside);
        }
        show_full_caption(response, text);
    }
}

fn show_full_caption(response: egui::Response, text: &str) {
    let response = response.on_hover_text(text);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    egui::Popup::menu(&response).show(|ui| {
        ui.set_max_width(ui.ctx().content_rect().width().min(360.0) - 20.0);
        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            ui.add(egui::Label::new(text).wrap().selectable(true));
        });
    });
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
        let next_span = state.next_caption_span(project);
        let max_height = (size.y - 42.0).max(170.0);
        egui::Window::new(if project.captions.iter().any(|cue| cue.overlay.is_some()) { "Captions and titles" } else { "Captions" }).id(egui::Id::unique("editor-caption-window"))
            .open(&mut open).collapsible(false).default_width(500.0_f32.min(size.x * 0.88))
            .default_height(575.0_f32.min(max_height))
            .max_width((size.x - 24.0).max(150.0)).max_height(max_height)
            .show(ctx, |ui| {
                let mut focus_text = false;
                ui.horizontal_wrapped(|ui| {
                    if ui.button("New at Playhead").clicked() { state.new_at(self.playhead); }
                    if ui.add_enabled(next_span.is_some(), egui::Button::new("New after cue"))
                        .on_hover_text("Start a new subtitle at the selected caption's exclusive end.")
                        .on_disabled_hover_text("Select a subtitle followed by a gap within the project.")
                        .clicked()
                    {
                        if let Some(span) = next_span {
                            state.new_at(span.start);
                            state.end = seconds(span.end);
                            focus_text = true;
                        }
                    }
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
                egui::ScrollArea::vertical().id_salt("editor-caption-fields")
                    .min_scrolled_height(0.0).auto_shrink([false, true]).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Start");
                            exact_seconds(ui, &mut state.start);
                            ui.label("End (exclusive)");
                            exact_seconds(ui, &mut state.end);
                        });
                        let label = ui.label(if state.overlay.is_some() { "Title text" } else { "Caption text" });
                        let text_rows = 3;
                        let line_height = ui.text_style_height(&egui::TextStyle::Body)
                            + ui.spacing().extra_text_line_spacing;
                        let text_height = line_height * text_rows as f32 + 8.0;
                        egui::ScrollArea::vertical().id_salt("editor-caption-text")
                            .min_scrolled_height(0.0).max_height(text_height)
                            .auto_shrink([false, true]).show(ui, |ui| {
                                let edit = ui.add(egui::TextEdit::multiline(&mut state.text)
                                    .font(egui::TextStyle::Body).desired_width(f32::INFINITY).desired_rows(text_rows))
                                    .labelled_by(label.id);
                                if focus_text { edit.request_focus(); }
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
                        if state.end <= state.start { ui.label("Set the end after the start."); }
                        if !state.message.is_empty() { ui.add(egui::Label::new(&state.message).wrap()); }
                        if !project.captions.is_empty() {
                            ui.separator();
                            ui.scope(|ui| {
                                ui.spacing_mut().scroll.floating = false;
                                let row_height = ui.spacing().interact_size.y;
                                let gap = ui.spacing().item_spacing.y;
                                let available = ui.available_height();
                                let rows = ((available + gap) / (row_height + gap))
                                    .floor().clamp(1.0, 4.0) as usize;
                                if available < row_height {
                                    // The outer scroll area reveals the list when even one row cannot fit.
                                    ui.add_space(available.max(0.0));
                                }
                                let list_height = rows as f32 * (row_height + gap) - gap;
                                let bar = if project.captions.len() > rows {
                                    egui::scroll_area::ScrollBarVisibility::AlwaysVisible
                                } else {
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden
                                };
                                egui::ScrollArea::vertical().id_salt("editor-caption-list")
                                    .min_scrolled_height(0.0).max_height(list_height)
                                    .scroll_bar_visibility(bar)
                                    .auto_shrink([false, true]).show(ui, |ui| {
                                        let mut cues = project.captions.iter().collect::<Vec<_>>();
                                        cues.sort_by_key(|cue| (cue.range.start, cue.id));
                                        for cue in cues {
                                            let kind = if cue.overlay.is_some() { "Title · " } else { "" };
                                            let name = format!("{}   {kind}{}", precise_clock(cue.range.start), cue.text.lines().next().unwrap_or(""));
                                            let row = egui::Button::selectable(state.selected == Some(cue.id), &name).truncate();
                                            if ui.add_sized([ui.available_width(), row_height], row).on_hover_text(&cue.text).clicked() {
                                                state.select(cue);
                                                action = Some(Action::Go(cue.range.start));
                                            }
                                        }
                                    });
                            });
                        }
                        if let Some(style) = state.overlay {
                            let range = Span { start: ticks(state.start), end: ticks(state.end) };
                            self.title_monitor.show(ui, project, self.revision, &state.text,
                                super::title_monitor::Placement::Over { id: state.selected, style, range });
                        }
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
    fn new_after_cue_uses_the_saved_end_and_stays_in_the_available_gap() {
        let mut project = Project::default();
        let s = TICKS_PER_SECOND;
        project.color([30; 3], 8 * s).unwrap();
        let first = project.caption("First".into(), Span { start: 0, end: 3 * s }).unwrap();
        let last = project.caption("Last".into(), Span { start: 7 * s, end: 8 * s }).unwrap();
        let title = project.timed_text("Title".into(), Span { start: 3 * s, end: 8 * s }, Some(OverlayStyle::default())).unwrap();
        let mut state = Captions { selected: Some(first), end: 1.0, ..Default::default() };
        assert_eq!(state.next_caption_span(&project), Some(Span { start: 3 * s, end: 5 * s }));

        let next = project.caption("Next".into(), Span { start: 4 * s, end: 5 * s }).unwrap();
        assert_eq!(state.next_caption_span(&project), Some(Span { start: 3 * s, end: 4 * s }));
        project.captions.iter_mut().find(|cue| cue.id == next).unwrap().range.start = 3 * s;
        assert_eq!(state.next_caption_span(&project), None);
        state.selected = Some(last);
        assert_eq!(state.next_caption_span(&project), None);
        state.selected = Some(title);
        assert_eq!(state.next_caption_span(&project), None);

        let last = project.captions.iter_mut().find(|cue| cue.id == last).unwrap();
        last.range = Span { start: 7 * s, end: 15 * s / 2 };
        state.selected = Some(last.id);
        assert_eq!(state.next_caption_span(&project), Some(Span { start: 15 * s / 2, end: 8 * s }));
    }

    #[test]
    fn caption_text_stays_visible_above_a_scrollable_mixed_cue_list() {
        for size in [egui::vec2(1180.0, 740.0), egui::vec2(690.0, 500.0), egui::vec2(360.0, 500.0)] {
            let context = egui::Context::default();
            crate::theme::install_fonts(&context);
            crate::theme::apply(&context, egui::Color32::LIGHT_BLUE, 1.0);
            let mut editor = Workbench::default();
            let project = &mut editor.history.project;
            let s = TICKS_PER_SECOND;
            let first = project.caption("First line\nSecond line\nThird line".into(), Span { start: 0, end: 4 * s }).unwrap();
            project.caption("Second cue".into(), Span { start: 4 * s, end: 8 * s }).unwrap();
            project.timed_text("Opening title".into(), Span { start: 0, end: 2 * s }, Some(OverlayStyle::default())).unwrap();
            project.timed_text("Closing title".into(), Span { start: 5 * s, end: 8 * s }, Some(OverlayStyle::default())).unwrap();
            let selected = project.captions.iter().find(|cue| cue.id == first).unwrap().clone();
            editor.captions.open_cue(&selected);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut shapes = Vec::new();
            for _ in 0..4 {
                let mut output = context.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    editor.caption_window_with(ui.ctx(), |_| None);
                });
                output.textures_delta.clear();
                shapes = output.shapes;
            }
            let mut expected = vec!["New after cue", "Save Caption", "End (exclusive)", "Caption text", "Third line"];
            if size.y >= 740.0 {
                expected.push("00:05.000   Title · Closing title");
            }
            for name in expected {
                assert!(shapes.iter().any(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return false; };
                    let Some(row) = text.galley.rows.iter().find(|row| row.glyphs.iter().map(|g| g.chr).eq(name.chars())) else {
                        return false;
                    };
                    let rect = row.rect().translate(text.pos.to_vec2());
                    screen.contains_rect(rect) && shape.clip_rect.contains_rect(rect)
                }), "{name} is missing or clipped at {size:?}");
            }
        }
    }

    #[test]
    fn resting_cue_list_only_shows_complete_rows_at_museum_and_compact_sizes() {
        for size in [egui::vec2(880.0, 560.0), egui::vec2(690.0, 500.0), egui::vec2(360.0, 500.0)] {
            let context = egui::Context::default();
            crate::theme::install_fonts(&context);
            crate::theme::apply(&context, egui::Color32::LIGHT_BLUE, 1.0);
            let mut editor = Workbench::default();
            let s = TICKS_PER_SECOND;
            let project = &mut editor.history.project;
            project.caption("Entrée libre".into(), Span { start: s, end: 3 * s }).unwrap();
            project.caption("Visita guiada".into(), Span { start: 3 * s, end: 5 * s }).unwrap();
            project.timed_text("Museum Screening".into(), Span { start: 56 * s / 10, end: 72 * s / 10 }, Some(OverlayStyle::default())).unwrap();
            editor.captions.open = true;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut shapes = Vec::new();
            for _ in 0..5 {
                let mut output = context.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    editor.caption_window_with(ui.ctx(), |_| None);
                });
                output.textures_delta.clear();
                shapes = output.shapes;
            }
            let mut visible = 0;
            for shape in &shapes {
                let egui::Shape::Text(text) = &shape.shape else { continue };
                if !text.galley.text().starts_with("00:0") { continue; }
                let bounds = text.visual_bounding_rect();
                let clip = shape.clip_rect.intersect(screen);
                if !clip.intersects(bounds) { continue; }
                assert!(clip.contains_rect(bounds), "clipped {:?} at {size:?}", text.galley.text());
                visible += 1;
            }
            if size.y >= 560.0 {
                assert_eq!(visible, 3, "expected the title and both subtitles at {size:?}");
            } else if size.x >= 690.0 {
                assert!(visible >= 1, "expected at least one complete cue at {size:?}");
            }
        }
    }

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
