//! The selected sound at editing scale, with frame-accurate project cues.

use super::{audio_wave::{self, WaveStatus}, paint_ruler, precise_clock, Item, Window, Workbench};
use crate::theme;
use cv_core::editor::{preview_frame, AssetKind, Id, Project, TICKS_PER_SECOND};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui};

const CUE_COLOR: Color32 = Color32::from_rgb(255, 195, 101);

#[derive(Clone, Copy)]
pub(super) struct FocusedWaveform {
    sound: Id,
    window: Option<Window>,
}

enum CueAction {
    Add(u64),
    Remove(u64),
    Jump(u64),
}

impl Workbench {
    pub(crate) fn waveform_open(&self) -> bool {
        self.timeline.focused_waveform.is_some()
    }

    pub(super) fn can_open_waveform(&self, item: &Item) -> bool {
        item.audio.and_then(|audio| self.history.project.asset(audio.asset))
            .is_some_and(|asset| asset.info.kind == AssetKind::Audio && !self.availability.missing(asset.id))
    }

    pub(super) fn open_waveform(&mut self, item: &Item, at: u64, ctx: &egui::Context) {
        if self.can_open_waveform(item) {
            self.timeline.focused_waveform = Some(FocusedWaveform { sound: item.selection.id(), window: None });
            if let Some(tick) = self.history.project.cue_frame_tick(at) {
                self.seek(tick, ctx);
            }
        }
    }

    pub(crate) fn waveform_view(&mut self, ui: &mut Ui, accent: Color32) {
        let Some(mut focus) = self.timeline.focused_waveform else { return };
        let project = &self.history.project;
        let Some(sound) = project.sounds.iter().find(|sound| sound.id == focus.sound) else {
            self.close_waveform(ui.ctx());
            return;
        };
        let Some(asset) = project.asset(sound.asset) else {
            self.close_waveform(ui.ctx());
            return;
        };
        let item = Item::sound(sound, asset, theme::SURFACE3, false, &self.availability);
        let duration = self.history.project.duration();

        let close = ui.horizontal_wrapped(|ui| {
            let close = ui.button("Back to Timeline").on_hover_text("Esc").clicked();
            ui.heading("Audio Waveform");
            ui.label(&item.label);
            close
        }).inner;
        if close || ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.close_waveform(ui.ctx());
            return;
        }

        let cursor = self.displayed_or_playhead();
        let fps = self.history.project.canvas.fps;
        let cue = self.history.project.cue_frame_tick(cursor);
        let at_cue = cue.and_then(|at| self.history.project.cue_frames()
            .find_map(|(saved, frame)| (frame == at).then_some(saved)));
        ui.horizontal_wrapped(|ui| {
            if ui.button(if self.preview.playing() { "Pause" } else { "Play" }).clicked() {
                self.toggle_play(ui.ctx());
            }
            self.frame_buttons(ui, duration);
            if let Some(frame) = preview_frame(cursor, duration, fps) {
                ui.monospace(format!("{} · Frame {}", precise_clock(cursor), frame + 1));
            }
            if ui.add_enabled(cue.is_some(), egui::Button::new(if at_cue.is_some() { "Remove Cue" } else { "Add Cue" })).clicked() {
                let action = at_cue.map(CueAction::Remove).or_else(|| cue.map(CueAction::Add));
                if let Some(action) = action { self.edit_cue(action, ui.ctx()); }
            }
        });

        let length = item.range.len();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Fit Clip").clicked() { focus.window = None; }
            let local = Window::visible(focus.window, length);
            let anchor = cursor.saturating_sub(item.at);
            let center = if (local.start..=local.start + local.span).contains(&anchor) {
                anchor
            } else {
                local.start + local.span / 2
            };
            let minimum = (TICKS_PER_SECOND / 10).min(length);
            for (label, enabled, factor) in [("Zoom In", local.span > minimum, 0.5), ("Zoom Out", local.span < length, 2.0)] {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    let span = ((local.span as f64 * factor).round() as u64).clamp(minimum, length);
                    focus.window = Some(Window::visible(Some(Window { start: center.saturating_sub(span / 2), span }), length));
                }
            }
            for (label, enabled, delta) in [("Pan Left", local.start > 0, -1), ("Pan Right", local.start + local.span < length, 1)] {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    let start = local.start.saturating_add_signed(delta * (local.span / 2).max(1) as i64);
                    focus.window = Some(Window::visible(Some(Window { start, span: local.span }), length));
                }
            }
        });
        self.timeline.focused_waveform = Some(focus);

        let local = Window::visible(focus.window, length);
        let window = Window { start: item.at + local.start, span: local.span };
        let width = ui.available_width();
        let (ruler, _) = ui.allocate_exact_size(egui::vec2(width, 28.0), Sense::hover());
        let axis = Rect::from_min_max(ruler.left_top() + egui::vec2(48.0, 0.0), ruler.right_bottom() - egui::vec2(4.0, 0.0));
        if !axis.is_positive() { return; }
        paint_ruler(ui, ruler, axis, window, cursor, accent);
        let height = (ui.available_height() - 25.0).clamp(64.0, 360.0);
        let (chart, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
        let wave = Rect::from_min_max(Pos2::new(axis.left(), chart.top()), Pos2::new(axis.right(), chart.bottom()));
        let pointer = ui.interact(wave.union(axis), ui.make_persistent_id("expanded-audio-waveform"), Sense::click_and_drag());
        pointer.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Seek Waveform"));

        self.timeline.waves.begin_frame();
        let painter = ui.painter_at(wave);
        painter.rect_filled(wave, 4.0, theme::SURFACE2);
        let asset = item.audio.and_then(|sound| self.history.project.asset(sound.asset));
        let state = if let Some(asset) = asset.filter(|asset| !self.availability.missing(asset.id)) {
            self.timeline.waves.status(&asset.path, asset.info.duration)
        } else {
            WaveStatus::Unavailable
        };
        match state {
            WaveStatus::Ready(data) => audio_wave::paint_detail(&painter, wave, window, &item, data),
            state => {
                let message = if matches!(state, WaveStatus::Loading) { "Analyzing audio…" } else { "Waveform unavailable" };
                painter.text(wave.center(), Align2::CENTER_CENTER, message, FontId::proportional(14.0), theme::TEXT_DIM);
            }
        }
        self.timeline.waves.schedule(ui.ctx());

        let project = &self.history.project;
        let marks = cue_positions(project);
        paint_cue_flags(ui, axis, window, &marks);
        paint_cue_lines(ui, wave, wave, window, &marks);
        let cursor_x = window.x(wave, cursor);
        if wave.x_range().contains(cursor_x) {
            painter.vline(cursor_x, wave.y_range(), Stroke::new(1.5, accent));
        }
        if pointer.clicked() || pointer.dragged() || pointer.drag_stopped() {
            if let Some(pos) = pointer.interact_pointer_pos() {
                let at = if pointer.clicked() {
                    cue_at(&marks, window, wave, pos.x).unwrap_or_else(|| window.tick(wave, pos.x))
                } else {
                    window.tick(wave, pos.x)
                };
                if let Some(tick) = project.cue_frame_tick(at) {
                    if tick != self.playhead || self.preview.playing() { self.seek(tick, ui.ctx()); }
                }
            }
        }
        ui.label("Click the waveform to seek to a frame. Add a cue to mark the playhead.");
        if let Some(super::super::Notice::Error(error)) = &self.notice {
            ui.colored_label(theme::DANGER, error);
        }
    }

    fn close_waveform(&mut self, ctx: &egui::Context) {
        self.timeline.focused_waveform = None;
        self.keep_cue_in_view(self.playhead);
        ctx.request_repaint();
    }

    fn keep_cue_in_view(&mut self, tick: u64) {
        if let Some(window) = self.timeline.window.as_mut() {
            if tick < window.start || tick >= window.start.saturating_add(window.span) {
                let domain = self.history.project.duration().max(2 * TICKS_PER_SECOND);
                window.start = tick.saturating_sub(window.span / 2).min(domain.saturating_sub(window.span));
            }
        }
    }

    fn edit_cue(&mut self, action: CueAction, ctx: &egui::Context) {
        match action {
            CueAction::Jump(at) => {
                if let Some(tick) = self.history.project.cue_frame_tick(at) {
                    self.keep_cue_in_view(tick);
                    self.seek(tick, ctx);
                }
            }
            action => {
                let result = self.history.edit(|project| match action {
                    CueAction::Add(at) => project.add_cue(at).map(|_| ()),
                    CueAction::Remove(at) => project.remove_cue(at),
                    CueAction::Jump(_) => unreachable!(),
                });
                // Cues are project edits, but they do not change the preview stream.
                match result {
                    Ok(()) => {
                        self.notice = None;
                        self.track_unsaved(ctx);
                    }
                    Err(error) => self.notice = Some(super::super::Notice::Error(format!("{error:#}"))),
                }
            }
        }
    }

    pub(super) fn cue_menu(&mut self, ui: &mut Ui) {
        let project = &self.history.project;
        let duration = project.duration();
        if duration == 0 && project.cues().is_empty() { return; }
        let at = project.cue_frame_tick(self.displayed_or_playhead());
        let mut action = None;
        ui.menu_button("Cue Markers", |ui| {
            let frames = project.cue_frames().collect::<Vec<_>>();
            let can_add = at.is_some_and(|tick| !frames.iter().any(|(_, frame)| *frame == tick));
            if ui.add_enabled(can_add, egui::Button::new("Add Cue Marker at Playhead")).clicked() {
                action = at.map(CueAction::Add);
                ui.close();
            }
            if project.cues().is_empty() {
                ui.label("No cue markers yet");
                ui.label("Sound cues are audio clips on the Effects lane.");
            } else {
                ui.separator();
                egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    for &tick in project.cues() {
                        ui.horizontal(|ui| {
                            let frame = frames.binary_search_by_key(&tick, |(stored, _)| *stored).ok().map(|index| frames[index].1);
                            let label = frame.map_or_else(|| format!("{} · Outside movie", precise_clock(tick)), precise_clock);
                            if ui.add_enabled(frame.is_some(), egui::Button::new(&label))
                                .on_hover_text(format!("Saved cue time {}", precise_clock(tick))).clicked() {
                                action = frame.map(CueAction::Jump);
                                ui.close();
                            }
                            if ui.small_button("Remove").on_hover_text(format!("Remove cue saved at {}", precise_clock(tick))).clicked() {
                                action = Some(CueAction::Remove(tick));
                            }
                        });
                    }
                });
            }
        });
        if let Some(action) = action { self.edit_cue(action, ui.ctx()); }
    }
}

pub(super) fn cue_positions(project: &Project) -> Vec<u64> {
    let mut ticks = project.cue_frames().map(|(_, tick)| tick).collect::<Vec<_>>();
    ticks.dedup();
    ticks
}

pub(super) fn cue_at(ticks: &[u64], window: Window, axis: Rect, x: f32) -> Option<u64> {
    visible_cues(ticks, window)
        .map(|tick| (tick, (window.x(axis, tick) - x).abs()))
        .filter(|(_, distance)| *distance <= 6.0)
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(tick, _)| tick)
}

fn visible_cues(ticks: &[u64], window: Window) -> impl Iterator<Item = u64> + '_ {
    let first = ticks.partition_point(|tick| *tick < window.start);
    ticks[first..].iter().copied().take_while(move |tick| *tick <= window.start + window.span)
}

pub(super) fn paint_cue_flags(ui: &Ui, axis: Rect, window: Window, ticks: &[u64]) {
    let painter = ui.painter_at(axis);
    for tick in visible_cues(ticks, window) {
        let x = window.x(axis, tick);
        let y = axis.bottom() - 6.0;
        let points = vec![Pos2::new(x - 5.0, y), Pos2::new(x + 5.0, y), Pos2::new(x, y + 6.0)];
        painter.add(egui::Shape::convex_polygon(points, CUE_COLOR, Stroke::NONE));
    }
}

pub(super) fn paint_cue_lines(ui: &Ui, content: Rect, axis: Rect, window: Window, ticks: &[u64]) {
    let painter = ui.painter_at(content);
    for tick in visible_cues(ticks, window) {
        painter.vline(window.x(axis, tick), content.y_range(), Stroke::new(1.0, CUE_COLOR.gamma_multiply(0.65)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_core::editor::{AssetInfo, SoundRole, Span};

    fn render(
        ctx: &egui::Context,
        editor: &mut Workbench,
        events: Vec<egui::Event>,
        focus: bool,
    ) -> egui::FullOutput {
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(810.0, 480.0));
        let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            if focus {
                editor.waveform_view(ui, Color32::WHITE);
            } else {
                editor.board(ui, editor.history.project.duration(), Color32::WHITE);
            }
        });
        output.textures_delta.clear();
        output
    }

    fn click(ctx: &egui::Context, editor: &mut Workbench, point: Pos2, focus: bool) -> egui::FullOutput {
        let mut output = egui::FullOutput::default();
        for pressed in [true, false] {
            output = render(ctx, editor, vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
                },
            ], focus);
        }
        output
    }

    fn cue_flag(output: &egui::FullOutput) -> Option<Pos2> {
        output.shapes.iter().find_map(|shape| {
            let egui::Shape::Path(path) = &shape.shape else { return None };
            (path.fill == CUE_COLOR && path.points.len() == 3).then(|| path.points[2] - egui::vec2(0.0, 3.0))
        })
    }

    #[test]
    fn overlapping_cues_use_the_snapped_frame_for_paint_and_hit_test() -> anyhow::Result<()> {
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        project.canvas.fps = 60;
        project.color([10; 3], TICKS_PER_SECOND)?;
        let a = project.add_cue(super::super::frame_tick(29, 60))?;
        let b = project.add_cue(TICKS_PER_SECOND / 2)?;
        project.canvas.fps = 24;
        let window = Window { start: TICKS_PER_SECOND * 45 / 100, span: TICKS_PER_SECOND / 10 };
        editor.timeline.window = Some(window);
        let marks = cue_positions(&editor.history.project);
        assert_eq!(marks, [b]);
        let axis = Rect::from_min_max(Pos2::ZERO, Pos2::new(700.0, 20.0));
        assert_eq!(cue_at(&marks, window, axis, window.x(axis, a)), None);
        assert_eq!(cue_at(&marks, window, axis, window.x(axis, b)), Some(b));
        let ctx = egui::Context::default();
        let output = render(&ctx, &mut editor, vec![], false);
        let flags = output.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Path(path) if path.fill == CUE_COLOR)).count();
        assert_eq!(flags, 1);
        click(&ctx, &mut editor, cue_flag(&output).unwrap(), false);
        assert_eq!(editor.playhead, b);
        assert_eq!(editor.history.project.cues(), &[a, b]);
        Ok(())
    }

    #[test]
    fn expanded_native_peak_seeks_a_frame_then_marks_the_ordinary_ruler() -> anyhow::Result<()> {
        const SECOND: u64 = TICKS_PER_SECOND;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Synthetic impulses.wav");
        audio_wave::tests::pulse_fixture(&path)?;
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        project.canvas.fps = 24;
        let asset = project.import(path, AssetInfo {
            kind: AssetKind::Audio, duration: 2 * SECOND, fps_milli: None, width: 0, height: 0,
        })?;
        project.add_sound(asset, SoundRole::Music, SECOND)?;
        project.sounds[0].range = Span { start: SECOND / 2, end: 7 * SECOND / 4 };
        let item = Item::sound(&project.sounds[0], project.asset(asset).unwrap(), theme::SURFACE3, false, &editor.availability);
        let ctx = egui::Context::default();
        editor.open_waveform(&item, SECOND, &ctx);
        assert!(editor.waveform_open());
        let started = std::time::Instant::now();
        let peak = loop {
            let output = render(&ctx, &mut editor, vec![], true);
            let mesh = output.shapes.iter().find_map(|shape| {
                let egui::Shape::Mesh(mesh) = &shape.shape else { return None };
                (mesh.vertices.first()?.color == Color32::from_gray(111)).then_some(mesh)
            });
            if let Some(mesh) = mesh {
                assert_eq!(mesh.vertices.len(), 8, "trim leaves a single rendered impulse");
                let left = mesh.vertices[0].pos.x;
                let width = mesh.vertices[1].pos.x - left;
                let peak = (mesh.vertices[4].pos.to_vec2() + mesh.vertices[6].pos.to_vec2()) / 2.0;
                assert!(((peak.x - left) / width - 0.6).abs() < 0.01, "peak is at trimmed project time");
                assert!((mesh.vertices[4].pos.y - mesh.vertices[6].pos.y).abs() > 150.0, "expanded peak is legible");
                break Pos2::new(peak.x, peak.y);
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(5), "native waveform did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let output = click(&ctx, &mut editor, peak, true);
        let tick = 7 * SECOND / 4;
        assert_eq!(editor.playhead, tick);
        let add = output.shapes.iter().find_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else { return None };
            (text.galley.text() == "Add Cue").then(|| text.visual_bounding_rect().center())
        }).expect("Add Cue is visible");
        let output = click(&ctx, &mut editor, add, true);
        assert_eq!(editor.history.project.cues(), &[tick]);
        assert!(cue_flag(&output).is_some(), "the waveform displays its cue");
        render(&ctx, &mut editor, vec![egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default(),
        }], true);
        assert!(!editor.waveform_open());
        editor.seek(0, &ctx);
        let output = render(&ctx, &mut editor, vec![], false);
        let flag = cue_flag(&output).expect("the ordinary ruler displays the cue");
        click(&ctx, &mut editor, flag, false);
        assert_eq!(editor.playhead, tick, "the ruler cue jumps to its exact frame");
        Ok(())
    }
}
