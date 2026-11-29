//! Timeline geometry and gestures calculated from the current frame's width.
mod audio_wave;
mod caption_lane;
mod focused_waveform;

use super::{clock, filename, frame_number, frame_tick, precise_clock, role_name, Generated, Selection, Workbench};
use super::availability::Availability;
use crate::theme;
use anyhow::Context as _;
use cv_core::editor::{Asset, AssetKind, AudioFade, Id, Project, Sound, SoundRole, Source, Span, TICKS_PER_SECOND};
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

const TICK_HEIGHT: f32 = 28.0;
const CARD_MARGIN: i8 = 8;
const OFFLINE_MARK_INSET: f32 = 2.5;

fn compact_toolbar(ui: &Ui, width: f32, portrait: bool) -> bool {
    let height = ui.ctx().viewport_rect().height();
    width < 880.0 || height < 590.0 || (portrait && height < 720.0)
}

fn ruler_height(ui: &Ui) -> f32 {
    if ui.ctx().viewport_rect().height() < 410.0 { 23.0 } else { TICK_HEIGHT }
}

/// Space for the ruler and a usable set of tracks, including the toolbar and margins.
pub(super) fn height_for_tracks(ui: &Ui, portrait: bool, text_rows: usize, tracks: usize) -> f32 {
    let width = ui.available_width() - 2.0 * f32::from(CARD_MARGIN);
    let compact = compact_toolbar(ui, width, portrait);
    let rows = if compact && width >= 320.0 { 1.0 } else { 2.0 };
    let spacing = ui.spacing().item_spacing.y;
    let toolbar = rows * (ui.spacing().interact_size.y + spacing);
    let lanes = tracks as f32 * LANE_HEIGHT + tracks.saturating_sub(1) as f32 * spacing;
    let captions = text_rows as f32 * (23.0 + spacing);
    2.0 * f32::from(CARD_MARGIN) + toolbar + ruler_height(ui) + spacing + lanes
        + captions + if compact { 1.0 } else { 5.0 }
}
const LANE_HEIGHT: f32 = 35.0;
const MIN_LANE_HEIGHT: f32 = 24.0;
const ROLES: [SoundRole; 3] = [SoundRole::Music, SoundRole::Voice, SoundRole::Effect];

fn track_viewport(available: f32, spacing: f32) -> (f32, f32) {
    let gaps = 3.0 * spacing;
    let row_height = ((available - gaps - 2.0) / 4.0).clamp(MIN_LANE_HEIGHT, LANE_HEIGHT);
    let height = (4.0 * row_height + gaps + 2.0).min(available.max(row_height));
    (row_height, height)
}

#[derive(Clone, Copy)]
pub(super) struct BinAsset(pub Id);

#[derive(Default)]
pub(super) struct Timeline {
    window: Option<Window>,
    track_layout: Option<Arc<TrackLayout>>,
    gesture: Option<Gesture>,
    caption_rows: caption_lane::CaptionRows,
    item_picker: Option<ItemPicker>,
    reveal_item: Option<Selection>,
    waves: audio_wave::Waves,
    focused_waveform: Option<focused_waveform::FocusedWaveform>,
}

struct ItemPicker {
    align: egui::RectAlign,
    filter: String,
}

struct TrackLayout {
    project_revision: u64,
    availability_revision: u64,
    lanes: Vec<Lane>,
    cues: Vec<u64>,
}

impl Timeline {
    fn track_layout(&mut self, project: &Project, revision: u64, availability: &Availability) -> Arc<TrackLayout> {
        if let Some(layout) = &self.track_layout {
            if layout.project_revision == revision && layout.availability_revision == availability.revision {
                return Arc::clone(layout);
            }
        }
        let layout = Arc::new(TrackLayout {
            project_revision: revision,
            availability_revision: availability.revision,
            lanes: lanes(project, availability),
            cues: focused_waveform::cue_positions(project),
        });
        self.track_layout = Some(Arc::clone(&layout));
        layout
    }

    pub(super) fn suspend_waveforms(&mut self) {
        self.waves.suspend();
    }

    pub(super) fn clear_waveforms(&mut self) {
        self.waves.clear();
    }

    pub(super) fn reset(&mut self) {
        self.waves.clear();
        *self = Self { waves: std::mem::take(&mut self.waves), ..Self::default() };
    }
}

#[derive(Clone, Copy)]
struct Window {
    start: u64,
    span: u64,
}

impl Window {
    fn visible(window: Option<Self>, duration: u64) -> Self {
        let mut window = window.unwrap_or(Self { start: 0, span: duration });
        window.span = window.span.clamp((TICKS_PER_SECOND / 10).min(duration), duration);
        window.start = window.start.min(duration - window.span);
        window
    }

    fn x(self, axis: Rect, tick: u64) -> f32 {
        let fraction = (tick as f64 - self.start as f64) / self.span as f64;
        axis.left() + axis.width() * fraction as f32
    }

    fn tick(self, axis: Rect, x: f32) -> u64 {
        self.start.saturating_add((self.span as f64 * f64::from(((x - axis.left()) / axis.width()).clamp(0.0, 1.0))).round() as u64)
    }
}

#[derive(Clone)]
struct Item {
    selection: Selection,
    at: u64,
    range: Span,
    limit: u64,
    label: String,
    rgb: Color32,
    offline: bool,
    audio: Option<AudioItem>,
}

impl Item {
    fn sound(sound: &Sound, asset: &Asset, rgb: Color32, repeated: bool, availability: &Availability) -> Self {
        Self {
            selection: Selection::Sound(sound.id), at: sound.at, range: sound.range, limit: asset.info.duration,
            label: filename(&asset.path), rgb, offline: availability.missing(asset.id),
            audio: Some(AudioItem { asset: sound.asset, gain: sound.gain, fade: sound.audio_fade, repeated }),
        }
    }
}

#[derive(Clone, Copy)]
struct AudioItem {
    asset: Id,
    gain: f64,
    fade: Option<AudioFade>,
    repeated: bool,
}

struct Lane {
    role: Option<SoundRole>,
    rows: Vec<Vec<Item>>,
}

#[derive(Clone, Copy)]
enum Drag {
    Move,
    TrimIn,
    TrimOut,
}

#[derive(Clone, Copy)]
enum ShotEdge {
    Beginning,
    End,
}

impl ShotEdge {
    fn index(self, len: usize) -> usize {
        match self {
            Self::Beginning => 0,
            Self::End => len - 1,
        }
    }
}

#[derive(Clone)]
struct Gesture {
    item: Item,
    kind: Drag,
    origin: f32,
    ticks_per_point: f64,
}

impl Workbench {
    pub(super) fn timeline(&mut self, ui: &mut Ui, accent: Color32) {
        egui::Frame::NONE.fill(theme::SURFACE).stroke(Stroke::new(1.0, theme::BORDER))
            .corner_radius(7).inner_margin(egui::Margin::same(CARD_MARGIN)).show(ui, |ui| {
                let width = ui.available_width();
                ui.set_min_width(width);
                let canvas = self.history.project.canvas;
                let compact = compact_toolbar(ui, width, canvas.height > canvas.width);
                let duration = self.history.project.duration();
                let domain = duration.max(2 * TICKS_PER_SECOND);
                let picker_id = ui.make_persistent_id("editor-select-item");
                if compact {
                    ui.horizontal_wrapped(|ui| {
                        ui.menu_button("Edit", |ui| self.edit_actions(ui));
                        self.shot_placement_menu(ui);
                        // Leave the row intact at narrow widths and keep the command in View there.
                        let preview_on_toolbar = width >= 520.0;
                        ui.menu_button("View", |ui| {
                            if !preview_on_toolbar { self.preview_shot_action(ui, true); }
                            self.navigation_actions(ui, domain, true);
                        });
                        self.item_picker(ui, picker_id);
                        if preview_on_toolbar { self.preview_shot_action(ui, false); }
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong("Timeline");
                        self.edit_actions(ui);
                        self.shot_placement_menu(ui);
                    });
                    ui.horizontal_wrapped(|ui| {
                        let hint = format!("Playhead {}\nType seconds or minutes:seconds", super::precise_clock(self.playhead));
                        if ui.button("Go to time…").on_hover_text(hint).clicked() {
                            self.seek_input = Some((String::new(), true));
                        }
                        self.item_picker(ui, picker_id);
                        self.preview_shot_action(ui, false);
                        self.navigation_actions(ui, domain, false);
                    });
                }
                ui.add_space(if compact { 1.0 } else { 5.0 });
                self.board(ui, domain, accent);
            });
    }

    fn edit_actions(&mut self, ui: &mut Ui) {
        if ui.add_enabled(self.history.can_undo(), egui::Button::new("Undo")).on_hover_text("Ctrl+Z").clicked() { self.undo(ui.ctx()); }
        if ui.add_enabled(self.history.can_redo(), egui::Button::new("Redo")).on_hover_text("Ctrl+Shift+Z").clicked() { self.redo(ui.ctx()); }
        let selected = self.selected.is_some();
        if ui.add_enabled(selected, egui::Button::new("Split")).on_hover_text("S · split selected item at playhead").clicked() { self.split(ui.ctx()); }
        if ui.add_enabled(selected, egui::Button::new("Duplicate")).clicked() { self.duplicate(ui.ctx()); }
        if ui.add_enabled(selected, egui::Button::new("Remove")).on_hover_text("Delete").clicked() { self.remove_selection(ui.ctx()); }
        if ui.button("+ Title").clicked() { self.start_generator(Generated::Title); }
        if ui.button("+ Color").clicked() { self.start_generator(Generated::Color); }
        let index = self.selected_shot_index();
        let earlier = index.is_some_and(|index| index > 0);
        let later = index.is_some_and(|index| index + 1 < self.history.project.shots.len());
        if ui.add_enabled(earlier, egui::Button::new("Move Earlier")).clicked() { self.move_selected(-1, ui.ctx()); }
        if ui.add_enabled(later, egui::Button::new("Move Later")).clicked() { self.move_selected(1, ui.ctx()); }
    }

    fn shot_placement_menu(&mut self, ui: &mut Ui) {
        ui.menu_button("Move or Copy", |ui| {
            let index = self.selected_shot_index();
            let len = self.history.project.shots.len();
            for (label, edge, copy) in [
                ("Move to Beginning", ShotEdge::Beginning, false),
                ("Move to End", ShotEdge::End, false),
                ("Duplicate at Beginning", ShotEdge::Beginning, true),
                ("Duplicate at End", ShotEdge::End, true),
            ] {
                let enabled = index.is_some_and(|index| copy || index != edge.index(len));
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    self.place_selected_shot(edge, copy, ui.ctx());
                    ui.close();
                }
            }
        }).response.on_hover_text("Move or duplicate the selected shot at either end");
    }

    fn preview_shot_action(&mut self, ui: &mut Ui, menu: bool) {
        let index = self.selected_shot_index();
        let project = &self.history.project;
        let response = ui.add_enabled(index.is_some(), egui::Button::new("Preview Shot"))
            .on_disabled_hover_text("Select a shot on the Video lane");
        if let Some(index) = index {
            let shot = &project.shots[index];
            let hint = format!("Video {} · {}\nGo to the first picture of the selected shot",
                index + 1, shot_name(project, &shot.source));
            if response.on_hover_text(hint).clicked() {
                if let Some(at) = project.shot_start(shot.id) {
                    self.preview_shot_at(at, shot.range.len(), ui.ctx());
                }
                if menu { ui.close(); }
            }
        }
    }

    fn navigation_actions(&mut self, ui: &mut Ui, domain: u64, menu: bool) {
        if menu {
            let has_frames = self.history.project.duration() > 0;
            for (label, delta) in [("Previous Frame", -1), ("Next Frame", 1)] {
                if ui.add_enabled(has_frames, egui::Button::new(label)).clicked() {
                    self.step(delta, ui.ctx());
                    ui.close();
                }
            }
        }
        if menu && ui.button("Go to time…").clicked() {
            self.seek_input = Some((String::new(), true));
            ui.close();
        }
        if ui.button("Fit").on_hover_text("Fit the full timeline").clicked() { self.timeline.window = None; }
        for (title, factor) in [("Zoom Out", 1.6), ("Zoom In", 0.625)] {
            let button = ui.button(if menu { title } else if factor > 1.0 { "−" } else { "+" });
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
            if button.on_hover_text(title).clicked() { self.zoom(domain, factor, self.playhead, 0.5); }
        }
        ui.menu_button("Pan", |ui| {
            if ui.button("Pan Left").clicked() { self.pan(domain, -0.3); ui.close(); }
            if ui.button("Pan Right").clicked() { self.pan(domain, 0.3); ui.close(); }
        });
        self.cue_menu(ui);
    }

    fn item_picker(&mut self, ui: &mut Ui, picker_id: egui::Id) {
        let project = &self.history.project;
        let width = ui.available_width().clamp(70.0, 138.0);
        let label = match self.selected {
            Some(Selection::Shot(_)) => self.selected_shot_index().map(|index| {
                let shot = &project.shots[index];
                let name = shot_name(project, &shot.source);
                if project.shots.iter().any(|other| other.id != shot.id && other.source == shot.source) {
                    format!("{}. {name}", index + 1)
                } else {
                    name
                }
            }),
            Some(Selection::Sound(id)) => project.sounds.iter().find(|sound| sound.id == id)
                .map(|sound| {
                    let name = project.asset(sound.asset).map(|asset| filename(&asset.path)).unwrap_or_default();
                    sound_summary(sound.at, sound.gain, &name)
                }),
            None => None,
        };
        let button_text = label.as_deref().unwrap_or("Select Item");
        let button = ui.add(egui::Button::new(button_text).right_text("▾")
            .min_size(egui::vec2(width, 0.0)).truncate());
        button.widget_info(|| {
            let mut info = egui::WidgetInfo::new(egui::Role::ComboBox);
            info.enabled = ui.is_enabled();
            info.current_text_value = Some(button_text.to_owned());
            info
        });

        let popup = egui::Popup::menu(&button).id(picker_id);
        if !popup.is_open() {
            self.timeline.item_picker = None;
        }
        let viewport = ui.ctx().content_rect();
        let anchor = popup.get_anchor_rect().unwrap_or(button.rect);
        let frame = egui::Frame::popup(ui.style());
        let margin = frame.total_margin().sum();
        let item_count = project.shots.len() + project.sounds.len();
        let searchable = item_count > 6;
        let spacing = ui.spacing();
        let row_height = spacing.interact_size.y;
        let query_height = if searchable { row_height + spacing.item_spacing.y } else { 0.0 };
        let chrome = margin.y + query_height;
        let desired_height = spacing.combo_height
            .min(row_height + item_count as f32 * (row_height + spacing.item_spacing.y));
        let above = anchor.top() - viewport.top() - chrome;
        let below = viewport.bottom() - anchor.bottom() - chrome;
        let first = self.timeline.item_picker.is_none();
        let align = self.timeline.item_picker.as_ref().map_or_else(
            || {
                if below >= desired_height || below >= above {
                    egui::RectAlign::BOTTOM_START
                } else {
                    egui::RectAlign::TOP_START
                }
            },
            |picker| picker.align,
        );
        let opens_above = align == egui::RectAlign::TOP_START;
        let room = if opens_above { above } else { below };
        let results_height = desired_height.min(room.max(row_height));
        let panel_width = 320.0_f32.min((viewport.width() - margin.x).max(1.0));
        let mut jump = None;
        let shown = popup.align(align).align_alternatives(&[])
            .width(panel_width + margin.x).frame(frame)
            .style(egui::style::StyleModifier::default())
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(panel_width);
                let picker = self.timeline.item_picker.get_or_insert_with(|| ItemPicker {
                    align,
                    filter: String::new(),
                });
                let mut search = String::new();
                let mut enter = false;
                let mut reset_scroll = first;
                if searchable {
                    let field = ui.add(egui::TextEdit::singleline(&mut picker.filter)
                        .id(picker_id.with("query"))
                        .hint_text("Shot number, name or time")
                        .desired_width(panel_width)
                        .min_size(egui::vec2(0.0, row_height))
                        .return_key(None)
                        .event_filter(egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
                    if first { field.request_focus(); }
                    reset_scroll |= field.changed();
                    search = picker.filter.trim().to_lowercase();
                    enter = !search.is_empty() && field.has_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                }

                // When opening above, keep the search at the same height while results narrow.
                let mut results = egui::ScrollArea::vertical().id_salt("results")
                    .min_scrolled_height(results_height).max_height(results_height)
                    .auto_shrink([false, !(searchable && opens_above)]);
                if reset_scroll { results = results.vertical_scroll_offset(0.0); }
                results.show(ui, |ui| {
                    if search.is_empty() {
                        let none = ui.selectable_value(&mut self.selected, None, "None");
                        if none.gained_focus() { none.scroll_to_me(None); }
                        if none.clicked() { ui.close(); }
                    }
                    let number = search.trim_start_matches('#').parse::<usize>().ok();
                    let mut first_match = None;
                    let mut matches = 0;
                    let mut draw = |ui: &mut Ui, selection: Selection, at: u64, ordinal: Option<usize>, label: String| {
                        let found = match number {
                            Some(n) => ordinal == Some(n),
                            None => search.is_empty() || label.to_lowercase().contains(&search),
                        };
                        if found {
                            matches += 1;
                            first_match.get_or_insert((selection, at));
                            let row = ui.add(egui::Button::selectable(self.selected == Some(selection), label.as_str())
                                .truncate()).on_hover_text(label);
                            if row.gained_focus() { row.scroll_to_me(None); }
                            if row.clicked() {
                                self.selected = Some(selection);
                                jump = Some(at);
                                ui.close();
                            }
                        }
                    };
                    let mut at = 0;
                    for (idx, shot) in project.shots.iter().enumerate() {
                        let name = shot_name(project, &shot.source);
                        let label = format!("Video {} · {} · {name}", idx + 1, clock(at));
                        draw(ui, Selection::Shot(shot.id), at, Some(idx + 1), label);
                        at += shot.range.len();
                    }
                    let mut sounds = project.sounds.iter().collect::<Vec<_>>();
                    sounds.sort_unstable_by_key(|sound| (sound.at, sound.id));
                    for sound in sounds {
                        let name = project.asset(sound.asset).map(|asset| filename(&asset.path)).unwrap_or_default();
                        let label = format!("{} · {}", role_name(sound.role), sound_summary(sound.at, sound.gain, &name));
                        draw(ui, Selection::Sound(sound.id), sound.at, None, label);
                    }
                    if matches == 0 {
                        ui.label("No matching items");
                    } else if enter && matches == 1 {
                        if let Some((selection, at)) = first_match {
                            self.selected = Some(selection);
                            jump = Some(at);
                            ui.close();
                        }
                    }
                });
            });
        if shown.is_some() {
            ui.ctx().accesskit_node_builder(picker_id, |node| {
                node.set_role(egui::accesskit::Role::ListBox);
            });
        }
        if !egui::Popup::is_id_open(ui.ctx(), picker_id) {
            self.timeline.item_picker = None;
            if shown.is_some() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                button.request_focus();
            }
        }
        let hint = "Select an item to show its track and go to its start";
        button.on_hover_text(label.map_or_else(|| hint.to_owned(), |name| format!("{name}\n{hint}")));
        if let Some(at) = jump {
            self.timeline.reveal_item = self.selected;
            self.jump_to_time(at, ui.ctx());
        }
    }

    fn board(&mut self, ui: &mut Ui, domain: u64, accent: Color32) {
        self.timeline.waves.begin_frame();
        let layout = self.timeline.track_layout(&self.history.project, self.revision, &self.availability);
        let total_rows: usize = layout.lanes.iter().map(|lane| lane.rows.len()).sum();
        let window = Window::visible(self.timeline.window, domain);
        let width = ui.available_width();
        let labels = (width * 0.22).clamp(54.0, 92.0);
        let (ruler, _) = ui.allocate_exact_size(egui::vec2(width, ruler_height(ui)), Sense::hover());
        let axis = Rect::from_min_max(ruler.left_top() + egui::vec2(labels, 0.0), ruler.right_bottom() - egui::vec2(9.0, 0.0));
        let response = ui.interact(axis, ui.make_persistent_id("editor-ruler"), Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Scrub Timeline"));
        let cursor = self.playhead;
        let cues = layout.cues.as_slice();
        if response.clicked() || response.dragged() || response.drag_stopped() {
            if let Some(pos) = response.interact_pointer_pos() {
                let marker = response.clicked().then(|| focused_waveform::cue_at(cues, window, axis, pos.x)).flatten();
                let at = marker.unwrap_or_else(|| self.snap(window.tick(axis, pos.x)));
                if self.playhead != at { self.seek(at, ui.ctx()); }
            }
        }
        self.axis_scroll(ui, &response, window, axis, domain);
        paint_ruler(ui, ruler, axis, window, cursor, accent);
        focused_waveform::paint_cue_flags(ui, axis, window, cues);
        if let Some(tick) = response.hover_pos().and_then(|pos| focused_waveform::cue_at(cues, window, axis, pos.x)) {
            response.on_hover_text(format!("Cue marker at {} · Click to seek", precise_clock(tick)));
        }
        self.caption_lane(ui, axis, window, accent);

        let mut drop = None;
        let mut select = None;
        let mut committed = None;
        let reveal_item = self.timeline.reveal_item.take();
        // Size tracks from the clipped viewport, regardless of which roles contain media.
        let available = ui.clip_rect().bottom() - ui.next_widget_position().y - f32::from(CARD_MARGIN);
        let (row_height, visible_height) = track_viewport(available, ui.spacing().item_spacing.y);
        egui::ScrollArea::vertical().id_salt("editor-track-scroll").max_height(visible_height)
            .min_scrolled_height(row_height).auto_shrink([false, true]).show(ui, |ui| {
                // Use the ruler's horizontal transform for every lane, including when the rows scroll vertically.
                let board_right = axis.right().min(ui.clip_rect().right());
                for (lane_index, lane) in layout.lanes.iter().enumerate() {
                    for (row_index, row) in lane.rows.iter().enumerate() {
                        let (track, _) = ui.allocate_exact_size(egui::vec2(width, row_height), Sense::hover());
                        if reveal_item.is_some_and(|selected| row.iter().any(|item| item.selection == selected)) {
                            ui.scroll_to_rect(track, None);
                        }
                        let content = Rect::from_min_max(Pos2::new(axis.left(), track.top()), Pos2::new(board_right, track.bottom()));
                        if !content.is_positive() { continue; }
                        let response = ui.interact(content, ui.make_persistent_id(("editor-drop", lane_index, row_index)), Sense::click());
                        if response.clicked() {
                            if let Some(pos) = response.interact_pointer_pos() {
                                select = Some(None);
                                let at = self.snap(window.tick(axis, pos.x));
                                self.seek(at, ui.ctx());
                            }
                        }
                        let name = lane.role.map_or("Video", role_name);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{name} track")));
                        paint_track(ui, track, content, name, row_index, row.is_empty(), total_rows);
                        if response.dnd_hover_payload::<BinAsset>().is_some() {
                            ui.painter_at(content).rect_stroke(content.shrink(1.0), 4.0, Stroke::new(1.5, accent), StrokeKind::Inside);
                        }
                        if let Some(asset) = response.dnd_release_payload::<BinAsset>() {
                            if let Some(pos) = ui.input(|input| input.pointer.interact_pos()) {
                                drop = Some((asset.0, self.snap(window.tick(axis, pos.x)), lane.role));
                            }
                        }
                        self.axis_scroll(ui, &response, window, axis, domain);
                        for item in visible_items(row, window) {
                            let end = item.at.saturating_add(item.range.len());
                            let left = window.x(axis, item.at);
                            let right = window.x(axis, end);
                            let rect = Rect::from_min_max(Pos2::new(left, content.top() + 4.0), Pos2::new(right, content.bottom() - 4.0))
                                .intersect(content);
                            if !rect.is_positive() || rect.width() < 0.5 { continue; }
                            let id = ui.make_persistent_id(("editor-item", item.selection.id()));
                            let target = rect.expand2(egui::vec2(0.0, (MIN_LANE_HEIGHT - rect.height()).max(0.0) * 0.5));
                            let clip = ui.interact(target.intersect(content), id, Sense::click_and_drag());
                            let selected = self.selected == Some(item.selection);
                            let sound_details = item.audio.map(|audio| sound_summary(item.at, audio.gain, &item.label));
                            clip.widget_info(|| {
                                let name = sound_details.as_deref().unwrap_or(&item.label);
                                let label = if item.offline {
                                    Cow::Owned(format!("{name} · Media offline"))
                                } else {
                                    Cow::Borrowed(name)
                                };
                                egui::WidgetInfo::selected(egui::Role::Button, true, selected, label.as_ref())
                            });
                            if clip.clicked() || clip.double_clicked() { select = Some(Some(item.selection)); }
                            let can_open_waveform = self.can_open_waveform(item);
                            if can_open_waveform {
                                clip.context_menu(|ui| {
                                    if ui.button("Expand Waveform").clicked() {
                                        self.open_waveform(item, item.at, ui.ctx());
                                        select = Some(Some(item.selection));
                                        ui.close();
                                    }
                                });
                            }
                            if clip.double_clicked() {
                                match item.selection {
                                    Selection::Shot(_) => self.preview_shot_at(item.at, item.range.len(), ui.ctx()),
                                    Selection::Sound(_) if can_open_waveform => {
                                        let at = clip.interact_pointer_pos().map_or(item.at, |pos| window.tick(axis, pos.x));
                                        self.open_waveform(item, at, ui.ctx());
                                    }
                                    Selection::Sound(_) => self.seek(item.at, ui.ctx()),
                                }
                            }

                            if let Some(pos) = clip.hover_pos() {
                                let edge = edge_at(pos.x, left, right, rect.width());
                                if !matches!(edge, Drag::Move) { ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal); }
                                else { ui.ctx().set_cursor_icon(CursorIcon::Grab); }
                            }
                            if clip.drag_started() {
                                if let Some(pos) = clip.interact_pointer_pos() {
                                    let origin = pos.x - clip.total_drag_delta().unwrap_or_default().x;
                                    let kind = edge_at(origin, left, right, rect.width());
                                    self.timeline.gesture = Some(Gesture {
                                        item: item.clone(), kind, origin,
                                        ticks_per_point: window.span as f64 / f64::from(axis.width()),
                                    });
                                    select = Some(Some(item.selection));
                                    self.pause();
                                }
                            }
                            if clip.drag_stopped() {
                                if let Some(gesture) = self.timeline.gesture.take() {
                                    if let Some(pos) = ui.input(|input| input.pointer.interact_pos()) {
                                        committed = Some((gesture, pos.x));
                                    }
                                }
                            }
                            let waveform_room = rect.height() >= 22.0 || rect.width() < 14.0;
                            let waveform = item.audio.filter(|_| !item.offline && waveform_room
                                && rect.width() >= 4.0 && ui.clip_rect().intersects(rect))
                                .and_then(|sound| self.history.project.asset(sound.asset))
                                .filter(|asset| asset.info.kind == AssetKind::Audio)
                                .and_then(|asset| self.timeline.waves.visible(&asset.path, asset.info.duration));
                            paint_item(ui, rect, item, selected, clip.has_focus(), accent,
                                waveform.map(|wave| (wave, axis, window)));
                            let instruction = match item.selection {
                                Selection::Shot(_) => "\nClick to select · Double-click to preview",
                                Selection::Sound(_) if can_open_waveform => "\nDouble-click to expand waveform",
                                Selection::Sound(_) => "",
                            };
                            let status = if item.offline { "\nMedia offline · Choose Relink to restore this source." } else { "" };
                            if let Some(details) = sound_details {
                                let text = format!("{details}\nDuration {}{status}{instruction}", precise_clock(item.range.len()));
                                if clip.has_focus() && !clip.dragged() && ui.clip_rect().intersects(rect) {
                                    egui::Tooltip::for_widget(&clip).show(|ui| { ui.label(text); });
                                } else {
                                    clip.on_hover_text(text);
                                }
                            } else {
                                clip.on_hover_text(format!("{}\nStart {} · Duration {}{status}{instruction}", item.label, precise_clock(item.at), clock(item.range.len())));
                            }
                        }
                        focused_waveform::paint_cue_lines(ui, content, axis, window, cues);
                        let x = window.x(axis, self.playhead);
                        if content.x_range().contains(x) {
                            ui.painter_at(content).line_segment([Pos2::new(x, content.top()), Pos2::new(x, content.bottom())], Stroke::new(1.6, accent));
                        }
                        if let Some((gesture, pos)) = self.timeline.gesture.as_ref().zip(ui.input(|i| i.pointer.interact_pos())) {
                            let tick = self.gesture_tick(gesture, pos.x);
                            let x = window.x(axis, tick);
                            if content.x_range().contains(x) {
                                ui.painter_at(content).line_segment(
                                    [Pos2::new(x, content.top()), Pos2::new(x, content.bottom())],
                                    Stroke::new(1.2, theme::TEXT_DIM),
                                );
                            }
                        }
                    }
                }
            });
        self.timeline.waves.schedule(ui.ctx());
        if let Some(selection) = select { self.selected = selection; }
        if let Some((id, at, role)) = drop { self.place_asset(id, Some(at), role, ui.ctx()); }
        if let Some((gesture, x)) = committed { self.commit_gesture(gesture, x, ui.ctx()); }
    }

    fn axis_scroll(&mut self, ui: &Ui, response: &egui::Response, window: Window, axis: Rect, duration: u64) {
        if let Some(pos) = response.hover_pos() {
            let (delta, modifiers) = ui.input(|input| (input.smooth_scroll_delta, input.modifiers));
            if modifiers.ctrl && delta.y.abs() > 0.1 {
                let anchor = window.tick(axis, pos.x);
                let fraction = ((pos.x - axis.left()) / axis.width()).clamp(0.0, 1.0);
                self.zoom(duration, (-f64::from(delta.y) * 0.008).exp(), anchor, f64::from(fraction));
                ui.input_mut(|input| input.smooth_scroll_delta.y = 0.0);
            } else if modifiers.shift && delta.y.abs() > 0.1 || delta.x.abs() > 0.1 {
                let x = if delta.x.abs() > 0.1 { delta.x } else { delta.y };
                self.pan(duration, -f64::from(x / axis.width()));
                ui.input_mut(|input| input.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
    }

    fn zoom(&mut self, duration: u64, factor: f64, center: u64, fraction: f64) {
        let window = Window::visible(self.timeline.window, duration);
        let span = (window.span as f64 * factor).round() as u64;
        let span = span.clamp((TICKS_PER_SECOND / 10).min(duration), duration);
        let start = center.saturating_sub((span as f64 * fraction).round() as u64);
        self.timeline.window = Some(Window::visible(Some(Window { start, span }), duration));
    }

    fn pan(&mut self, duration: u64, fraction: f64) {
        let window = Window::visible(self.timeline.window, duration);
        let start = window.start.saturating_add_signed((window.span as f64 * fraction).round() as i64);
        self.timeline.window = Some(Window::visible(Some(Window { start, span: window.span }), duration));
    }

    fn snap(&self, at: u64) -> u64 {
        let fps = self.history.project.canvas.fps;
        frame_tick(frame_number(at, fps), fps)
    }

    fn gesture_tick(&self, gesture: &Gesture, x: f32) -> u64 {
        let base = match gesture.kind {
            Drag::TrimOut => gesture.item.at.saturating_add(gesture.item.range.len()),
            _ => gesture.item.at,
        };
        self.snap(base.saturating_add_signed((f64::from(x - gesture.origin) * gesture.ticks_per_point).round() as i64))
    }

    fn commit_gesture(&mut self, gesture: Gesture, x: f32, ctx: &egui::Context) {
        let target = self.gesture_tick(&gesture, x);
        let item = gesture.item;
        let min = frame_tick(1, self.history.project.canvas.fps).min(item.range.len());
        if matches!((gesture.kind, item.selection), (Drag::Move, Selection::Shot(_))) {
            let midpoint = target.saturating_add(item.range.len() / 2);
            let id = item.selection.id();
            let index = self.insertion_index(midpoint, Some(id));
            self.change(ctx, |project| project.move_shot(id, index));
            return;
        }

        self.change(ctx, |project| {
            let (range, fade, at) = match item.selection {
                Selection::Shot(id) => {
                    let shot = project.shots.iter_mut().find(|shot| shot.id == id).context("Select a video item")?;
                    (&mut shot.range, &mut shot.audio_fade, None)
                }
                Selection::Sound(id) => {
                    let sound = project.sounds.iter_mut().find(|sound| sound.id == id).context("Select an audio item")?;
                    (&mut sound.range, &mut sound.audio_fade, Some(&mut sound.at))
                }
            };
            let mut next = *range;
            match gesture.kind {
                Drag::Move => { if let Some(at) = at { *at = target; } }
                Drag::TrimIn => {
                    let new_start = if target >= item.at {
                        item.range.start.saturating_add(target - item.at)
                    } else {
                        item.range.start.saturating_sub(item.at - target)
                    }.min(item.range.end.saturating_sub(min));
                    if let Some(at) = at {
                        *at = item.at.saturating_add(new_start).saturating_sub(item.range.start);
                    }
                    next.start = new_start;
                }
                Drag::TrimOut => {
                    next.end = item.range.start.saturating_add(target.saturating_sub(item.at))
                        .clamp(item.range.start.saturating_add(min), item.limit);
                }
            }
            super::inspector::trim_and_fade(range, fade, next, None)
        });
    }

    pub(super) fn split(&mut self, ctx: &egui::Context) {
        let Some(selection) = self.selected else { return; };
        let at = match selection { Selection::Shot(_) => self.snap(self.playhead), Selection::Sound(_) => self.playhead };
        if let Some(id) = self.change(ctx, |project| project.split(selection.id(), at)) {
            match selection {
                Selection::Shot(_) => self.selected = Some(Selection::Shot(id)),
                Selection::Sound(_) => self.select_added_sound(id, ctx),
            }
        }
    }

    fn duplicate(&mut self, ctx: &egui::Context) {
        let Some(selection) = self.selected else { return; };
        if let Some(id) = self.change(ctx, |project| project.duplicate(selection.id())) {
            match selection {
                Selection::Shot(_) => self.selected = Some(Selection::Shot(id)),
                Selection::Sound(_) => self.select_added_sound(id, ctx),
            }
        }
    }

    pub(super) fn remove_selection(&mut self, ctx: &egui::Context) {
        let Some(selection) = self.selected else { return; };
        self.change(ctx, |project| project.remove(selection.id()));
    }

    pub(super) fn selected_shot_index(&self) -> Option<usize> {
        let Some(Selection::Shot(id)) = self.selected else { return None; };
        self.history.project.shots.iter().position(|shot| shot.id == id)
    }

    fn move_selected(&mut self, delta: isize, ctx: &egui::Context) {
        let Some(index) = self.selected_shot_index() else { return; };
        let shots = &self.history.project.shots;
        let id = shots[index].id;
        let target = index.saturating_add_signed(delta).min(shots.len() - 1);
        if target != index { self.change(ctx, |project| project.move_shot(id, target)); }
    }

    fn place_selected_shot(&mut self, edge: ShotEdge, copy: bool, ctx: &egui::Context) {
        let Some(index) = self.selected_shot_index() else { return; };
        let shots = &self.history.project.shots;
        let id = shots[index].id;
        if !copy && index == edge.index(shots.len()) { return; }
        if let Some(id) = self.change(ctx, |project| {
            let placed = if copy { project.duplicate(id)? } else { id };
            project.move_shot(placed, edge.index(project.shots.len()))?;
            Ok(placed)
        }) {
            self.selected = Some(Selection::Shot(id));
        }
    }

    fn preview_shot_at(&mut self, at: u64, length: u64, ctx: &egui::Context) {
        let fps = self.history.project.canvas.fps;
        let first_picture = first_picture_at_or_after(at, fps);
        // The edit boundary can precede this shot's first pictured frame.
        let target = if first_picture < at.saturating_add(length) { first_picture } else { at };
        self.jump_to_time(target, ctx);
    }

    pub(super) fn select_added_sound(&mut self, id: Id, ctx: &egui::Context) {
        self.selected = Some(Selection::Sound(id));
        self.timeline.reveal_item = self.selected;
        if let Some(at) = self.history.project.sounds.iter().find(|sound| sound.id == id).map(|sound| sound.at) {
            self.reveal_time(at);
        }
        ctx.request_repaint();
    }

    fn reveal_time(&mut self, target: u64) {
        if let Some(window) = self.timeline.window.as_mut() {
            if target < window.start || target >= window.start.saturating_add(window.span) {
                window.start = target.saturating_sub(window.span / 3).min(self.history.project.duration().saturating_sub(window.span));
            }
        }
    }

    fn jump_to_time(&mut self, target: u64, ctx: &egui::Context) {
        self.reveal_time(target);
        self.seek(target, ctx);
    }
}

fn first_picture_at_or_after(at: u64, fps: u32) -> u64 {
    let nearest = frame_number(at, fps);
    let index = nearest.saturating_add(u64::from(frame_tick(nearest, fps) < at));
    frame_tick(index, fps)
}

fn shot_name(project: &Project, source: &Source) -> String {
    match source {
        Source::Asset(id) => project.asset(*id).map(|asset| filename(&asset.path)).unwrap_or_else(|| "Missing media".into()),
        Source::Title(title) => title.clone(),
        Source::Color(_) => "Color matte".into(),
    }
}

fn sound_summary(at: u64, gain: f64, name: &str) -> String {
    format!("{} · {} · {name}", precise_clock(at), gain_label(gain))
}

fn gain_label(gain: f64) -> String {
    let percent = egui::emath::format_with_decimals_in_range(gain * 100.0, 0..=1);
    format!("{percent}%")
}

fn lanes(project: &Project, availability: &Availability) -> Vec<Lane> {
    let mut at = 0;
    let video = project.shots.iter().enumerate().map(|(index, shot)| {
        let limit = match shot.source {
            Source::Asset(id) => project.asset(id).filter(|asset| asset.info.kind == AssetKind::Video)
                .map_or(i64::MAX as u64, |asset| asset.info.duration),
            _ => i64::MAX as u64,
        };
        let rgb = match shot.source {
            Source::Color([r, g, b]) => Color32::from_rgb(r, g, b),
            Source::Title(_) => Color32::from_gray(91),
            Source::Asset(_) => Color32::from_gray(69),
        };
        let label = format!("{}. {}", index + 1, shot_name(project, &shot.source));
        let offline = matches!(shot.source, Source::Asset(id) if availability.missing(id));
        let item = Item { selection: Selection::Shot(shot.id), at, range: shot.range, limit, label, rgb, offline, audio: None };
        at += shot.range.len();
        item
    }).collect();
    let mut result = vec![Lane { role: None, rows: vec![video] }];
    let mut occurrences = HashMap::new();
    for sound in &project.sounds {
        *occurrences.entry(sound.asset).or_insert(0) += 1;
    }
    for (role, rgb) in ROLES.into_iter().zip([Color32::from_gray(82), Color32::from_gray(67), Color32::from_gray(94)]) {
        let mut items = project.sounds.iter().filter(|sound| sound.role == role).collect::<Vec<_>>();
        items.sort_by_key(|sound| (sound.at, sound.id));
        let mut rows: Vec<Vec<Item>> = vec![Vec::new()];
        for sound in items {
            let Some(asset) = project.asset(sound.asset) else { continue; };
            let index = rows.iter().position(|row| row.last().is_none_or(|last| last.at.saturating_add(last.range.len()) <= sound.at))
                .unwrap_or(rows.len());
            if rows.len() == index { rows.push(Vec::new()); }
            let repeated = occurrences.get(&sound.asset).is_some_and(|count| *count > 1);
            rows[index].push(Item::sound(sound, asset, rgb, repeated, availability));
        }
        result.push(Lane { role: Some(role), rows });
    }
    result
}

// Items in one row are ordered and never overlap. Boundary-only contact has no visible width.
fn visible_items(row: &[Item], window: Window) -> &[Item] {
    let first = row.partition_point(|item| item.at.saturating_add(item.range.len()) <= window.start);
    let end = window.start.saturating_add(window.span);
    let count = row[first..].partition_point(|item| item.at < end);
    &row[first..first + count]
}

fn edge_at(x: f32, left: f32, right: f32, visible_width: f32) -> Drag {
    let tolerance = (visible_width * 0.28).min(11.0);
    if visible_width < 12.0 { Drag::Move }
    else if (x - left).abs() <= tolerance { Drag::TrimIn }
    else if (x - right).abs() <= tolerance { Drag::TrimOut }
    else { Drag::Move }
}

fn paint_ruler(ui: &Ui, ruler: Rect, axis: Rect, window: Window, cursor: u64, accent: Color32) {
    let painter = ui.painter_at(ruler);
    painter.rect_filled(ruler, 4.0, theme::SIDEBAR);
    painter.text(ruler.left_center() + egui::vec2(6.0, 0.0), Align2::LEFT_CENTER, "Time",
        FontId::proportional(12.0), theme::TEXT_DIM);
    let approx = window.span as f64 * 80.0 / f64::from(axis.width().max(1.0));
    let power = 10.0_f64.powf(approx.max(1.0).log10().floor());
    let interval = ([1.0, 2.0, 5.0, 10.0].into_iter().find(|value| power * value >= approx).unwrap_or(10.0) * power).round().max(1.0) as u64;
    let end = window.start.saturating_add(window.span);
    let first = window.start.div_ceil(interval).saturating_mul(interval);
    let placed = ui.painter_at(axis);
    let mut tick = first;
    while tick <= end {
        let x = window.x(axis, tick);
        placed.line_segment([Pos2::new(x, axis.bottom() - 5.0), Pos2::new(x, axis.bottom())], Stroke::new(1.0, theme::BORDER_STRONG));
        let name = if interval < TICKS_PER_SECOND { clock(tick) } else { clock(tick).split('.').next().unwrap_or_default().to_owned() };
        let galley = placed.layout_no_wrap(name, FontId::monospace(11.0), theme::TEXT_DIM);
        if x + galley.size().x + 3.0 <= axis.right() {
            placed.galley(Pos2::new(x + 3.0, axis.top() + 4.0), galley, theme::TEXT_DIM);
        }
        let Some(next) = tick.checked_add(interval) else { break; };
        tick = next;
    }
    let x = window.x(axis, cursor);
    if axis.x_range().contains(x) {
        placed.line_segment([Pos2::new(x, axis.top()), Pos2::new(x, axis.bottom())], Stroke::new(1.6, accent));
        placed.circle_filled(Pos2::new(x, axis.top() + 3.0), 3.0, accent);
    }
}

fn paint_track(ui: &Ui, track: Rect, content: Rect, label: &str, row: usize, empty: bool, total_rows: usize) {
    let painter = ui.painter_at(track);
    painter.rect_filled(track, 0.0, theme::SIDEBAR);
    painter.rect_filled(content, 4.0, theme::SURFACE2);
    if row == 0 {
        painter.text(track.left_center() + egui::vec2(6.0, 0.0), Align2::LEFT_CENTER, label,
            FontId::new(12.0, theme::semibold()), theme::TEXT);
    }
    if empty && total_rows == 4 && content.width() >= 170.0 {
        let hint = if label == "Video" { "Drop video or images here" } else { "Drop audio here" };
        painter.text(content.left_center() + egui::vec2(7.0, 0.0), Align2::LEFT_CENTER, hint,
            FontId::proportional(11.0), theme::TEXT_FAINT);
    }
}

fn item_label(item: &Item, fits: impl Fn(&str) -> bool) -> Cow<'_, str> {
    let name = item.label.as_str();
    let Some(audio) = item.audio else { return Cow::Borrowed(name); };
    let stem = std::path::Path::new(name).file_stem().and_then(|name| name.to_str()).unwrap_or(name);
    if audio.gain != 1.0 {
        let gain = gain_label(audio.gain);
        for base in [name, stem] {
            let label = format!("{base} · {gain}");
            if fits(&label) { return Cow::Owned(label); }
        }
        if (audio.repeated || (!fits(name) && !fits(stem))) && fits(&gain) {
            return Cow::Owned(gain);
        }
    }
    if fits(name) { return Cow::Borrowed(name); }
    if audio.repeated {
        let start = egui::emath::format_with_decimals_in_range(super::seconds(item.at), 0..=2);
        let start = format!("{start}s");
        let label = format!("{stem} · {start}");
        if fits(&label) { return Cow::Owned(label); }
        if fits(&start) { return Cow::Owned(start); }
    }
    Cow::Borrowed(stem)
}

fn paint_offline_marker(painter: &egui::Painter, rect: Rect) {
    // Keep the cue below the filename. A single dash stays visible on sub-label-width items.
    let y = rect.bottom() - OFFLINE_MARK_INSET;
    let stroke = Stroke::new(1.3, theme::TEXT_DIM);
    if rect.width() < 8.0 {
        painter.hline(rect.x_range(), y, stroke);
        return;
    }
    let mut x = rect.left() + 2.5;
    let end = rect.right() - 2.5;
    while x < end {
        painter.hline(x..=(x + 4.0).min(end), y, stroke);
        x += 7.0;
    }
}

fn paint_item(
    ui: &Ui,
    rect: Rect,
    item: &Item,
    selected: bool,
    focused: bool,
    accent: Color32,
    waveform: Option<(&cv_media::editor::waveform::AudioWaveform, Rect, Window)>,
) {
    let painter = ui.painter_at(rect);
    let border = if focused { theme::TEXT } else if selected { accent } else { theme::BORDER_STRONG };
    let fill = if item.offline { theme::SURFACE3 } else { item.rgb };
    painter.rect(rect, 4.0, fill, Stroke::new(if selected || focused { 1.8 } else { 1.0 }, border), StrokeKind::Inside);
    if item.offline {
        paint_offline_marker(&painter, rect);
    }
    if let Some((waveform, axis, window)) = waveform {
        audio_wave::paint(&painter, rect, axis, window, item, waveform, selected);
    }
    if rect.width() >= 14.0 {
        let color = theme::on_fill(fill);
        let font = FontId::proportional(12.0);
        let handles = selected && rect.width() >= 35.0;
        let padding = if rect.width() >= 70.0 { 6.0 } else if handles { 5.0 } else { 3.0 };
        let available = rect.width() - 2.0 * padding;
        let fits = |text: &str| painter.layout_no_wrap(text.to_owned(), font.clone(), color).size().x <= available;
        let mut label = item_label(item, fits);
        if item.offline {
            let full = format!("{label} · Offline");
            if fits(&full) { label = Cow::Owned(full); }
        }
        let mut text = egui::text::LayoutJob::simple(label.into_owned(), font, color, available);
        text.wrap.max_rows = 1;
        text.wrap.break_anywhere = true;
        let galley = painter.layout_job(text);
        let centered = rect.center().y - galley.size().y * 0.5;
        let y = if waveform.is_some() {
            rect.top() + 1.0
        } else if item.offline {
            centered.min(rect.bottom() - OFFLINE_MARK_INSET - 1.0 - galley.mesh_bounds.bottom())
        } else {
            centered
        };
        painter.galley(Pos2::new(rect.left() + padding, y), galley, color);
        if handles {
            for x in [rect.left() + 3.5, rect.right() - 3.5] {
                painter.line_segment([Pos2::new(x, rect.center().y - 6.0), Pos2::new(x, rect.center().y + 6.0)], Stroke::new(2.5, accent));
            }
        }
    }
}

#[cfg(test)]
mod offline_tests {
    use super::*;
    use cv_core::editor::AssetInfo;

    #[test]
    fn timeline_layout_updates_after_edits_or_missing_files_and_excludes_touching_edges() -> anyhow::Result<()> {
        let mut project = Project::default();
        let footage = project.import("Test.mp4".into(), AssetInfo {
            kind: AssetKind::Video, fps_milli: Some(25_000), duration: TICKS_PER_SECOND, width: 320, height: 192,
        })?;
        for _ in 0..3 { project.append(footage)?; }
        let mut availability = Availability::default();
        availability.sync(&project.assets);
        let mut timeline = Timeline::default();
        let initial = timeline.track_layout(&project, 0, &availability);
        let again = timeline.track_layout(&project, 0, &availability);
        assert!(Arc::ptr_eq(&initial, &again));
        let row = &initial.lanes[0].rows[0];
        let visible = visible_items(row, Window { start: TICKS_PER_SECOND, span: TICKS_PER_SECOND });
        assert_eq!(visible.len(), 1);
        assert!(visible[0].selection == Selection::Shot(project.shots[1].id));
        assert_eq!(visible_items(row, Window { start: TICKS_PER_SECOND - 1, span: 2 }).len(), 2);
        assert!(visible_items(row, Window { start: 3 * TICKS_PER_SECOND, span: 1 }).is_empty());

        availability.mark_offline(footage);
        let offline = timeline.track_layout(&project, 0, &availability);
        assert!(!Arc::ptr_eq(&initial, &offline));
        assert!(offline.lanes[0].rows[0].iter().all(|item| item.offline));
        project.color([70; 3], TICKS_PER_SECOND)?;
        let edited = timeline.track_layout(&project, 1, &availability);
        assert_eq!(edited.lanes[0].rows[0].len(), 4);
        assert!(!edited.lanes[0].rows[0][3].offline);
        timeline.reset();
        assert!(!Arc::ptr_eq(&edited, &timeline.track_layout(&project, 1, &availability)));
        Ok(())
    }

    #[test]
    #[ignore = "release-mode editor timeline preparation benchmark"]
    fn benchmark_repeated_timeline_layout() -> anyhow::Result<()> {
        use std::{hint::black_box, time::Instant};
        let mut project = Project::default();
        project.color([65; 3], TICKS_PER_SECOND)?;
        let picture = project.shots[0].clone();
        project.shots = (0..4000).map(|index| {
            let mut shot = picture.clone();
            shot.id = (index + 100) as Id;
            shot
        }).collect();
        let availability = Availability::default();
        let mut timeline = Timeline::default();
        let window = Window { start: 2700 * TICKS_PER_SECOND, span: 5 * TICKS_PER_SECOND };
        let passes = 240;
        let mut seen = 0;
        let start = Instant::now();
        for _ in 0..passes {
            let full = lanes(black_box(&project), &availability);
            seen += full[0].rows[0].iter().filter(|item| {
                item.at < window.start + window.span && item.at + item.range.len() > window.start
            }).count();
        }
        let previous = start.elapsed();
        let start = Instant::now();
        for _ in 0..passes {
            let current = timeline.track_layout(black_box(&project), 0, &availability);
            seen -= visible_items(black_box(&current.lanes[0].rows[0]), window).len();
        }
        let current = start.elapsed();
        assert_eq!(seen, 0);
        println!("4000 pictures, 5 visible, {passes} preparations: rebuild {previous:?}, cached including first build {current:?}");
        Ok(())
    }

    #[test]
    fn cached_state_marks_every_occurrence_and_relink_restores_appearance() -> anyhow::Result<()> {
        let mut project = Project::default();
        let picture = AssetInfo { kind: AssetKind::Video, fps_milli: Some(30_000), duration: TICKS_PER_SECOND, width: 1280, height: 720 };
        let sound = AssetInfo { kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND, width: 0, height: 0 };
        let footage = project.import("Footage.mp4".into(), picture)?;
        let cue = project.import("Cue.wav".into(), sound)?;
        let voice = project.import("Voice.wav".into(), sound)?;
        project.append(footage)?;
        project.title("Slate".into(), TICKS_PER_SECOND)?;
        project.append(footage)?;
        project.color([60; 3], TICKS_PER_SECOND)?;
        project.add_sound(cue, SoundRole::Music, 0)?;
        project.add_sound(voice, SoundRole::Voice, 0)?;
        project.add_sound(cue, SoundRole::Effect, TICKS_PER_SECOND)?;

        let mut availability = Availability::default();
        availability.sync(&project.assets);
        let items = |project: &Project, availability: &Availability| {
            lanes(project, availability).into_iter().flat_map(|lane| lane.rows.into_iter().flatten()).collect::<Vec<_>>()
        };
        let online = items(&project, &availability);
        assert_eq!(online.len(), 7);
        assert!(online.iter().all(|item| !item.offline));
        availability.mark_offline(footage);
        availability.mark_offline(cue);
        let offline = items(&project, &availability);
        assert_eq!(offline.iter().map(|item| item.offline).collect::<Vec<_>>(),
            [true, false, true, false, true, false, true]);
        for (before, after) in online.iter().zip(&offline) {
            assert_eq!((before.selection.id(), before.at, before.range, &before.label),
                (after.selection.id(), after.at, after.range, &after.label));
        }

        project.relink(footage, "recovered/Footage.mp4".into(), picture)?;
        project.relink(cue, "recovered/Cue.wav".into(), sound)?;
        availability.sync(&project.assets);
        assert!(items(&project, &availability).iter().all(|item| !item.offline));
        Ok(())
    }

    #[test]
    fn offline_indicator_remains_visible_on_short_and_selected_items() {
        let ctx = egui::Context::default();
        let accent = Color32::from_rgb(59, 130, 246);
        let mut item = Item {
            selection: Selection::Shot(1), at: 0, range: Span { start: 0, end: 1 }, limit: 1,
            label: "1. Clip.mp4".into(), rgb: Color32::from_gray(69), offline: false, audio: None,
        };
        for (width, selected, focused) in [(1.0, true, false), (5.0, false, true), (172.0, true, false), (172.0, false, false)] {
            let rect = Rect::from_min_size(Pos2::new(24.0, 32.0), egui::vec2(width, 16.0));
            for offline in [false, true] {
                item.offline = offline;
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    paint_item(ui, rect, &item, selected, focused, accent, None);
                });
                output.textures_delta.clear();
                let block = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(block) if block.rect == rect => Some(block),
                    _ => None,
                }).unwrap();
                assert_eq!(block.fill, if offline { theme::SURFACE3 } else { item.rgb });
                assert_eq!(block.stroke.color, if focused { theme::TEXT } else if selected { accent } else { theme::BORDER_STRONG });

                let mut marks = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::LineSegment { points, stroke } if stroke.color == theme::TEXT_DIM => Some((points, stroke)),
                    _ => None,
                }).peekable();
                assert_eq!(marks.peek().is_some(), offline);
                for (points, stroke) in marks {
                    assert!(points.iter().all(|point| rect.contains(*point)));
                    assert_eq!(points[0].y, rect.bottom() - OFFLINE_MARK_INSET);
                    if width < 8.0 {
                        assert_eq!(points[1].x - points[0].x, width);
                    }
                    if width >= 14.0 {
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                            if text.galley.text() == "1. Clip.mp4 · Offline" && text.visual_bounding_rect().bottom() < points[0].y - stroke.width / 2.0)));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    fn picker_frame(
        ctx: &egui::Context,
        editor: &mut Workbench,
        screen: egui::Vec2,
        position: Pos2,
        picker_id: egui::Id,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let screen = Rect::from_min_size(Pos2::ZERO, screen);
        let mut input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        input.viewports.get_mut(&input.viewport_id).unwrap().native_pixels_per_point = Some(1.25);
        let mut output = ctx.run_ui(input, |ui| {
            ui.add_space(position.y);
            ui.horizontal(|ui| {
                ui.add_space(position.x);
                editor.item_picker(ui, picker_id);
            });
        });
        output.textures_delta.clear();
        output
    }

    fn render(ctx: &egui::Context, editor: &mut Workbench, events: Vec<egui::Event>) -> Vec<(String, Pos2)> {
        let output = picker_frame(
            ctx, editor, egui::vec2(445.0, 384.0), Pos2::ZERO, egui::Id::new("picker"), events,
        );
        output.shapes.iter().filter_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else { return None };
            Some((text.galley.text().to_owned(), text.visual_bounding_rect().center()))
        }).collect()
    }

    #[test]
    fn orders_sound_picker_by_start_and_id_after_numbered_shots() {
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        project.title("Slate".into(), 6 * TICKS_PER_SECOND).unwrap();
        let asset = project.import("Soft cue.wav".into(), cv_core::editor::AssetInfo {
            kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND / 2,
            width: 0, height: 0,
        }).unwrap();
        project.add_sound(asset, SoundRole::Effect, 7 * TICKS_PER_SECOND).unwrap();
        project.add_sound(asset, SoundRole::Effect, 4 * TICKS_PER_SECOND).unwrap();
        project.title("Credits".into(), 3 * TICKS_PER_SECOND).unwrap();
        project.add_sound(asset, SoundRole::Music, TICKS_PER_SECOND).unwrap();
        project.add_sound(asset, SoundRole::Voice, 4 * TICKS_PER_SECOND).unwrap();
        project.sounds[1].gain = 0.5;
        project.sounds[3].gain = 0.25;
        // Even if project storage lists the tied entries in reverse, their IDs break the tie.
        project.sounds.swap(1, 3);

        let ctx = egui::Context::default();
        let labels = render(&ctx, &mut editor, vec![]);
        let button = labels.iter().find(|(label, _)| label == "Select Item").unwrap().1;
        for pressed in [true, false] {
            render(&ctx, &mut editor, vec![egui::Event::PointerMoved(button), egui::Event::PointerButton {
                pos: button, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
            }]);
        }
        let mut rows: Vec<_> = render(&ctx, &mut editor, vec![]).into_iter()
            .filter(|(label, _)| label.starts_with("Video ") || label.ends_with("Soft cue.wav"))
            .collect();
        rows.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
        assert_eq!(rows.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), [
            "Video 1 · 00:00.000 · Slate",
            "Video 2 · 00:06.000 · Credits",
            "Music · 00:01.000 · 100% · Soft cue.wav",
            "Effects · 00:04.000 · 50% · Soft cue.wav",
            "Voice · 00:04.000 · 25% · Soft cue.wav",
            "Effects · 00:07.000 · 100% · Soft cue.wav",
        ]);
    }

    #[test]
    fn compact_track_viewport_reveals_the_selected_effect() {
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        project.title("Slate".into(), 6 * TICKS_PER_SECOND).unwrap();
        let asset = project.import("Soft cue.wav".into(), cv_core::editor::AssetInfo {
            kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND / 2,
            width: 0, height: 0,
        }).unwrap();
        let effect = project.add_sound(asset, SoundRole::Effect, TICKS_PER_SECOND).unwrap();
        let order: Vec<_> = lanes(project, &editor.availability).iter().map(|lane| lane.role).collect();
        assert_eq!(order, [None, Some(SoundRole::Music), Some(SoundRole::Voice), Some(SoundRole::Effect)]);

        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let mut time = 0.0;
        let mut draw = |editor: &mut Workbench| {
            time += 1.0 / 60.0;
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(720.0, 112.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                editor.board(ui, 6 * TICKS_PER_SECOND, Color32::WHITE);
            });
            output.textures_delta.clear();
            output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == "Effects" && shape.clip_rect.contains_rect(text.visual_bounding_rect())))
        };
        assert!(!draw(&mut editor), "Effects should start below this track viewport");
        editor.timeline.reveal_item = Some(Selection::Sound(effect));
        assert!((0..30).any(|_| draw(&mut editor)), "Effects should be visible within half a second of selection");
        assert!(editor.timeline.reveal_item.is_none());
    }

    #[test]
    fn track_height_fits_four_rows_when_possible_and_stops_at_the_minimum() {
        for (available, expected_height) in [(84.0, 24.0), (124.0, 24.5), (152.0, 31.5), (200.0, 35.0)] {
            let (row_height, viewport) = track_viewport(available, 8.0);
            assert_eq!(row_height, expected_height);
            assert!(viewport <= available);
            assert_eq!(viewport >= 4.0 * row_height + 24.0, available >= 120.0);
        }
        assert_eq!(track_viewport(8.0, 8.0), (24.0, 24.0));
    }

    #[test]
    fn media_bin_sound_add_reveals_its_row_and_keeps_the_playhead() {
        let mut editor = Workbench::default();
        editor.history.project.color([55; 3], 11 * TICKS_PER_SECOND).unwrap();
        let source = editor.history.project.import("Soft cue.wav".into(), cv_core::editor::AssetInfo {
            kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND / 2, width: 0, height: 0,
        }).unwrap();
        editor.bin_lanes.choose(source, SoundRole::Effect);
        editor.timeline.window = Some(Window { start: 5 * TICKS_PER_SECOND, span: 3 * TICKS_PER_SECOND });
        editor.playhead = 6 * TICKS_PER_SECOND;
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx, theme::TEXT, 1.0);

        editor.place_asset(source, Some(TICKS_PER_SECOND), None, &ctx);
        let sound = &editor.history.project.sounds[0];
        assert_eq!(sound.role, SoundRole::Effect);
        assert!(editor.selected == Some(Selection::Sound(sound.id)));
        assert!(editor.timeline.reveal_item == editor.selected);
        assert_eq!(editor.timeline.window.as_ref().unwrap().start, 0);
        assert_eq!(editor.playhead, 6 * TICKS_PER_SECOND);

        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(720.0, 180.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            editor.board(ui, 11 * TICKS_PER_SECOND, Color32::WHITE);
        });
        output.textures_delta.clear();
        let labels: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => Some(text.galley.text()),
            _ => None,
        }).collect();
        for label in ["Video", "Music", "Voice", "Effects"] {
            assert!(labels.contains(&label), "missing {label} in {labels:?}");
        }
        assert_eq!(labels.iter().filter(|&&label| label == "Drop audio here").count(), 2);
        assert!(editor.timeline.reveal_item.is_none());
    }

    #[test]
    fn short_sound_repeats_show_start_or_adjusted_gain() {
        let mut project = Project::default();
        project.color([55; 3], 11 * TICKS_PER_SECOND).unwrap();
        let source = project.import("Soft cue.wav".into(), cv_core::editor::AssetInfo {
            kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND / 2, width: 0, height: 0,
        }).unwrap();
        for start in [TICKS_PER_SECOND, 9 * TICKS_PER_SECOND / 2, 8 * TICKS_PER_SECOND] {
            project.add_sound(source, SoundRole::Effect, start).unwrap();
        }
        project.sounds[1].gain = 0.5;
        let lanes = lanes(&project, &Availability::default());
        let effects = &lanes.last().unwrap().rows[0];
        let narrow: Vec<_> = effects.iter().map(|item| item_label(item, |text| text.len() <= 4)).collect();
        assert_eq!(narrow, ["1s", "50%", "8s"]);
        assert_eq!(item_label(&effects[0], |_| true), "Soft cue.wav");
        assert_eq!(item_label(&effects[1], |_| true), "Soft cue.wav · 50%");
        assert_eq!(sound_summary(effects[1].at, 0.5, &effects[1].label), "00:04.500 · 50% · Soft cue.wav");
    }

    #[test]
    fn filtering_the_compact_picker_keeps_the_search_rect_and_side() {
        let mut editor = Workbench::default();
        for _ in 0..44 { editor.history.project.color([30; 3], TICKS_PER_SECOND).unwrap(); }
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx, theme::TEXT, 1.0);
        let picker_id = egui::Id::new("compact-picker");
        let query_id = picker_id.with("query");
        let screen = egui::vec2(880.0, 560.0); // 1100 × 700 native at 125%.
        let compact = Pos2::new(326.0, 353.0);
        let higher = Pos2::new(326.0, 80.0);
        let render = |editor: &mut Workbench, position, events| {
            picker_frame(&ctx, editor, screen, position, picker_id, events)
        };
        let key = |key| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default(),
        };
        let locate_label = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label
                    && shape.clip_rect.contains_rect(text.visual_bounding_rect()) => {
                    Some(text.visual_bounding_rect())
                }
                _ => None,
            })
        };
        let open = |editor: &mut Workbench, position| {
            let output = render(editor, position, vec![]);
            let button = locate_label(&output, "Select Item").unwrap();
            let pos = button.center();
            for pressed in [true, false] {
                render(editor, position, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
                }]);
            }
            render(editor, position, vec![]);
            button
        };

        let button = open(&mut editor, compact);
        let query = ctx.read_response(query_id).unwrap().rect;
        assert!(query.bottom() < button.top());
        let visible = render(&mut editor, compact, vec![]);
        let first_result = locate_label(&visible, "Video 1 · 00:00.000 · Color matte").unwrap();
        assert!(locate_label(&visible, "Video 44 · 00:43.000 · Color matte").is_none());
        render(&mut editor, compact, vec![
            egui::Event::PointerMoved(first_result.center()),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -100.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Default::default(),
            },
        ]);
        let scrolled = render(&mut editor, compact, vec![]);
        assert_ne!(locate_label(&scrolled, "Video 1 · 00:00.000 · Color matte"), Some(first_result));
        assert_eq!(ctx.read_response(query_id).unwrap().rect, query);

        for (text, result) in [
            ("3", "Video 3 · 00:02.000 · Color matte"),
            ("9", "Video 39 · 00:38.000 · Color matte"),
            ("x", "No matching items"),
        ] {
            render(&mut editor, compact, vec![egui::Event::Text(text.into())]);
            let output = render(&mut editor, compact, vec![]);
            assert!(locate_label(&output, result).is_some(), "missing {result}");
            assert_eq!(ctx.read_response(query_id).unwrap().rect, query);
        }
        render(&mut editor, compact, vec![key(egui::Key::Escape)]);
        assert!(!egui::Popup::is_id_open(&ctx, picker_id));
        assert!(editor.selected.is_none());

        open(&mut editor, compact);
        let output = render(&mut editor, compact, vec![egui::Event::Text("#39".into())]);
        assert!(locate_label(&output, "#39").is_some(), "query focus and text survive reopening");
        for _ in 0..2 {
            render(&mut editor, compact, vec![]);
            assert_eq!(ctx.read_response(query_id).unwrap().rect, query);
        }
        render(&mut editor, compact, vec![key(egui::Key::Enter)]);
        assert!(!egui::Popup::is_id_open(&ctx, picker_id));
        assert!(editor.selected == Some(Selection::Shot(editor.history.project.shots[38].id)));
        assert_eq!(editor.playhead, 38 * TICKS_PER_SECOND);

        editor.selected = None;
        let button = open(&mut editor, higher);
        let below = ctx.read_response(query_id).unwrap().rect;
        assert!(below.top() > button.bottom());
        render(&mut editor, higher, vec![egui::Event::Text("#39".into())]);
        render(&mut editor, higher, vec![]);
        assert_eq!(ctx.read_response(query_id).unwrap().rect, below);

        let resized = egui::vec2(810.0, 465.0);
        let moved = Pos2::new(compact.x, 312.0);
        for _ in 0..2 { picker_frame(&ctx, &mut editor, resized, moved, picker_id, vec![]); }
        assert!(ctx.read_response(query_id).unwrap().rect.top() > moved.y);
        picker_frame(&ctx, &mut editor, resized, moved, picker_id, vec![key(egui::Key::ArrowDown)]);
        picker_frame(&ctx, &mut editor, resized, moved, picker_id, vec![]);
        assert!(ctx.memory(|memory| memory.focused()).is_some_and(|id| id != query_id));
        picker_frame(&ctx, &mut editor, resized, moved, picker_id, vec![key(egui::Key::Enter)]);
        assert!(!egui::Popup::is_id_open(&ctx, picker_id));
        assert!(editor.selected == Some(Selection::Shot(editor.history.project.shots[38].id)));
    }

    #[test]
    fn type_a_shot_number_to_select_a_late_occurrence() {
        let mut editor = Workbench::default();
        for _ in 0..44 { editor.history.project.color([30; 3], TICKS_PER_SECOND).unwrap(); }
        let ctx = egui::Context::default();
        let labels = render(&ctx, &mut editor, vec![]);
        let button = labels.iter().find(|(label, _)| label == "Select Item").unwrap().1;
        for pressed in [true, false] {
            render(&ctx, &mut editor, vec![egui::Event::PointerMoved(button), egui::Event::PointerButton {
                pos: button, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
            }]);
        }
        render(&ctx, &mut editor, vec![]);
        let rows = render(&ctx, &mut editor, vec![egui::Event::Text("#43".into())]);
        let videos: Vec<_> = rows.iter().filter(|(label, _)| label.starts_with("Video ")).collect();
        assert_eq!(videos.len(), 1, "the number must match one occurrence");
        assert!(videos[0].0.starts_with("Video 43 ·"));
        render(&ctx, &mut editor, vec![egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default(),
        }]);
        assert!(editor.selected == Some(Selection::Shot(editor.history.project.shots[42].id)));
        assert_eq!(editor.playhead, 42 * TICKS_PER_SECOND);
    }
}

#[cfg(test)]
mod shot_placement_tests {
    use super::*;

    fn sequence() -> (Workbench, [Id; 3]) {
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        project.canvas.fps = 25;
        let wide = project.title("Wide".into(), 15 * TICKS_PER_SECOND / 10).unwrap();
        let replay = project.title("Replay".into(), 7 * TICKS_PER_SECOND).unwrap();
        let closing = project.title("Final whistle".into(), 2 * TICKS_PER_SECOND).unwrap();
        (editor, [wide, replay, closing])
    }

    fn shot_ids(editor: &Workbench) -> Vec<Id> {
        editor.history.project.shots.iter().map(|shot| shot.id).collect()
    }

    #[test]
    fn moves_the_selected_shot_to_either_edge_in_one_undo_step() {
        for (edge, selected_index, expected) in [
            (ShotEdge::Beginning, 2, [2, 0, 1]),
            (ShotEdge::End, 0, [1, 2, 0]),
        ] {
            let ctx = egui::Context::default();
            let (mut editor, ids) = sequence();
            let original = editor.history.project.clone();
            let selected = Some(Selection::Shot(ids[selected_index]));
            editor.selected = selected;
            editor.playhead = TICKS_PER_SECOND;
            editor.place_selected_shot(edge, false, &ctx);
            let expected = expected.map(|index| ids[index]);
            assert_eq!(shot_ids(&editor), expected);
            assert!(editor.selected == selected);
            assert_eq!(editor.playhead, TICKS_PER_SECOND);

            editor.place_selected_shot(edge, false, &ctx);
            editor.undo(&ctx);
            assert!(editor.history.project == original);
            assert!(!editor.history.can_undo());
            assert!(editor.selected == selected);
            editor.redo(&ctx);
            assert_eq!(shot_ids(&editor), expected);
            assert!(editor.selected == selected);
        }
    }

    #[test]
    fn inserts_a_selected_copy_at_either_edge_without_disturbing_originals() {
        for (edge, source_index, copy_index) in [(ShotEdge::Beginning, 2, 0), (ShotEdge::End, 0, 3)] {
            let ctx = egui::Context::default();
            let (mut editor, ids) = sequence();
            let original = editor.history.project.clone();
            editor.selected = Some(Selection::Shot(ids[source_index]));
            editor.playhead = TICKS_PER_SECOND;
            editor.place_selected_shot(edge, true, &ctx);

            let mut shots = editor.history.project.shots.clone();
            let duplicate = shots.remove(copy_index);
            assert!(!ids.contains(&duplicate.id));
            assert!(editor.selected == Some(Selection::Shot(duplicate.id)));
            let mut expected = original.shots[source_index].clone();
            expected.id = duplicate.id;
            assert!(duplicate == expected);
            assert!(shots == original.shots);
            assert_eq!(editor.playhead, TICKS_PER_SECOND);

            let edited = editor.history.project.clone();
            editor.undo(&ctx);
            assert!(editor.history.project == original);
            assert!(!editor.history.can_undo());
            assert!(editor.selected.is_none());
            editor.redo(&ctx);
            assert!(editor.history.project == edited);
        }
    }

    #[test]
    fn adjacent_editing_still_uses_the_original_controls_and_playhead() {
        let ctx = egui::Context::default();
        let (mut editor, [wide, replay, closing]) = sequence();
        editor.selected = Some(Selection::Shot(replay));
        editor.playhead = 3 * TICKS_PER_SECOND;
        editor.duplicate(&ctx);
        let duplicate = editor.selected.unwrap().id();
        assert_eq!(shot_ids(&editor), [wide, replay, duplicate, closing]);

        editor.move_selected(1, &ctx);
        assert_eq!(shot_ids(&editor), [wide, replay, closing, duplicate]);
        editor.undo(&ctx);
        assert_eq!(shot_ids(&editor), [wide, replay, duplicate, closing]);
        assert!(editor.selected == Some(Selection::Shot(duplicate)));

        editor.selected = Some(Selection::Shot(replay));
        assert_eq!(editor.playhead, 3 * TICKS_PER_SECOND);
        editor.split(&ctx);
        let right = editor.selected.unwrap().id();
        assert_ne!(right, replay);
        assert_eq!(shot_ids(&editor), [wide, replay, right, duplicate, closing]);
        assert_eq!(editor.history.project.shots[1].range.end, 15 * TICKS_PER_SECOND / 10);
        assert_eq!(editor.history.project.shots[2].range.start, 15 * TICKS_PER_SECOND / 10);
    }

    fn render(ctx: &egui::Context, editor: &mut Workbench, size: egui::Vec2, events: Vec<egui::Event>) -> Vec<(String, Pos2)> {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| editor.timeline(ui, Color32::WHITE));
        output.textures_delta.clear();
        output.shapes.iter().filter_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else { return None };
            Some((text.galley.text().to_owned(), text.visual_bounding_rect().center()))
        }).collect()
    }

    fn click(ctx: &egui::Context, editor: &mut Workbench, size: egui::Vec2, pos: Pos2) {
        for pressed in [true, false] {
            render(ctx, editor, size, vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ]);
        }
    }

    fn button(labels: &[(String, Pos2)], name: &str) -> Pos2 {
        labels.iter().find(|(label, _)| label == name).unwrap_or_else(|| panic!("missing {name}: {labels:?}")).1
    }

    #[test]
    fn place_shot_and_preview_are_accessible_in_wide_and_compact_timelines() {
        for (size, preview_in_menu) in [
            (egui::vec2(1000.0, 680.0), false),
            (egui::vec2(720.0, 560.0), false),
            (egui::vec2(420.0, 384.0), true),
        ] {
            let ctx = egui::Context::default();
            let (mut editor, ids) = sequence();
            // Two frames leave no room for a label on either occurrence in the strip.
            editor.history.project.shots[2].range.end = 2 * TICKS_PER_SECOND / 25;
            editor.selected = Some(Selection::Shot(ids[2]));
            editor.playhead = 8 * TICKS_PER_SECOND;
            let labels = render(&ctx, &mut editor, size, vec![]);
            assert_eq!(labels.iter().filter(|(name, _)| name == "Final whistle").count(), 1);
            click(&ctx, &mut editor, size, button(&labels, "Move or Copy"));
            let menu = render(&ctx, &mut editor, size, vec![]);
            click(&ctx, &mut editor, size, button(&menu, "Duplicate at Beginning"));
            let ids_after = shot_ids(&editor);
            assert_eq!(&ids_after[1..], &ids);
            assert!(editor.selected == Some(Selection::Shot(ids_after[0])));
            assert_eq!(editor.playhead, 8 * TICKS_PER_SECOND);

            let controls = render(&ctx, &mut editor, size, vec![]);
            assert_eq!(controls.iter().filter(|(name, _)| name == "1. Final whistle").count(), 1);
            let board = lanes(&editor.history.project, &editor.availability);
            assert_eq!(board[0].rows[0][0].label, "1. Final whistle");
            assert_eq!(board[0].rows[0][3].label, "4. Final whistle");
            let preview_count = |controls: &[(String, Pos2)]| {
                controls.iter().filter(|(name, _)| name == "Preview Shot").count()
            };
            assert_eq!(preview_count(&controls), if preview_in_menu { 0 } else { 1 });
            let preview = if preview_in_menu {
                click(&ctx, &mut editor, size, button(&controls, "View"));
                let menu = render(&ctx, &mut editor, size, vec![]);
                assert_eq!(preview_count(&menu), 1);
                button(&menu, "Preview Shot")
            } else {
                button(&controls, "Preview Shot")
            };
            let project = editor.history.project.clone();
            let revision = editor.revision;
            click(&ctx, &mut editor, size, preview);
            assert_eq!(editor.playhead, 0);
            assert!(editor.selected == Some(Selection::Shot(ids_after[0])));
            assert!(editor.history.project == project);
            assert_eq!(editor.revision, revision);
        }
    }

    #[test]
    fn single_click_keeps_the_playhead_and_double_click_shows_an_off_grid_shot() {
        for size in [egui::vec2(1000.0, 680.0), egui::vec2(720.0, 560.0)] {
            let ctx = egui::Context::default();
            let (mut editor, ids) = sequence();
            editor.playhead = 9 * TICKS_PER_SECOND;
            let labels = render(&ctx, &mut editor, size, vec![]);
            let title = button(&labels, "3. Final whistle");
            click(&ctx, &mut editor, size, title);
            assert!(editor.selected == Some(Selection::Shot(ids[2])));
            assert_eq!(editor.playhead, 9 * TICKS_PER_SECOND);
            click(&ctx, &mut editor, size, title);
            assert_eq!(editor.playhead, 852 * TICKS_PER_SECOND / 100);
            assert!(!editor.history.can_undo());
        }
    }
}
