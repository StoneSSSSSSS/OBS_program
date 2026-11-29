//! The independent Editor page. Recording and Clips keep their shared player.
mod availability;
mod bin_lanes;
mod captions;
mod inspector;
mod music_audition;
mod portable;
mod preview;
mod recovery;
mod relink_review;
mod timeline;
mod title_monitor;

use super::{editor_layout::{region, remember_interaction_rect}, workbench_wiki::{self, Wiki}};
use crate::{app::Ctx, qa_driver, theme};
use anyhow::{bail, Context as _, Result};
use cv_core::editor::{frame_number, frame_tick, last_frame, preview_frame, Asset, AssetInfo, AssetKind, History, Id, Project, SoundRole, TICKS_PER_SECOND};
use eframe::egui::{self, Align, Color32, Key, Layout, Margin, Rect, RichText, Sense, Ui, Vec2};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

const PROJECT_EXTENSION: &str = "cvproj";
const MEDIA_ROW_HEIGHT: f32 = 32.0;
const COMPACT_WIDTH: f32 = 600.0;
const PREVIEW_DIVIDER_HEIGHT: f32 = 13.0;

struct PreviewHeight {
    visible: f32,
    minimum: f32,
    maximum: f32,
}

impl PreviewHeight {
    fn for_portrait_workspace(ui: &Ui, text_rows: usize, preference: Option<f32>) -> Option<Self> {
        let divider = PREVIEW_DIVIDER_HEIGHT + 2.0 * ui.spacing().item_spacing.y;
        let remaining = |tracks| ui.available_height() - divider - timeline::height_for_tracks(ui, true, text_rows, tracks);
        let minimum = 222.0;
        let room_for_two_tracks = remaining(2);
        if room_for_two_tracks < minimum {
            return None;
        }
        let default = (3..=4).rev().map(remaining).find(|height| *height >= 250.0)
            .unwrap_or(room_for_two_tracks).min(625.0);
        let maximum = remaining(1).min(900.0);
        Some(Self { visible: preference.unwrap_or(default).clamp(minimum, maximum), minimum, maximum })
    }

    fn for_workspace(
        ui: &Ui, compact: bool, dock_open: bool, portrait: bool, text_rows: usize, preference: Option<f32>,
    ) -> Option<Self> {
        let available = ui.available_height();
        let divider = PREVIEW_DIVIDER_HEIGHT + 2.0 * ui.spacing().item_spacing.y;
        let controls = if compact && dock_open { 144.0 } else { timeline::height_for_tracks(ui, portrait, text_rows, 1) };
        let minimum = if compact { 122.0 } else { 188.0 };
        let room = available - divider - controls;
        if compact && room < minimum {
            return None;
        }

        let maximum = room.clamp(minimum, 900.0);
        let default = if compact {
            (available * 0.60).min((maximum - 18.0).max(minimum))
        } else {
            let comfortable = if portrait { (available * 0.66).min(625.0) } else { (available * 0.56).min(398.0) };
            let fit = |rows| available - divider - timeline::height_for_tracks(ui, portrait, rows, 4);
            // Leave room for the first title without moving the tools. At short heights the picture takes priority.
            let single_row = fit(1);
            let readable = if portrait { 250.0 } else { minimum };
            let fit_tracks = if text_rows <= 1 && single_row >= readable { single_row } else { fit(text_rows) };
            // Fit the four main tracks when there is room for a usable preview as well.
            comfortable.min(fit_tracks.max(minimum))
        };
        Some(Self { visible: preference.unwrap_or(default).clamp(minimum, maximum), minimum, maximum })
    }
}
const MIN_WINDOW: Vec2 = egui::vec2(360.0, 500.0);
pub(crate) const STANDARD_MIN_WINDOW: Vec2 = egui::vec2(690.0, 500.0);

pub(crate) fn set_min_window(ctx: &egui::Context, active: bool) {
    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(
        if active { MIN_WINDOW } else { STANDARD_MIN_WINDOW },
    ));
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Workbench,
    Wiki,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Dock {
    #[default]
    Media,
    Inspector,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Shot(Id),
    Sound(Id),
}

impl Selection {
    fn id(self) -> Id {
        match self {
            Self::Shot(id) | Self::Sound(id) => id,
        }
    }
}

#[derive(Clone, Copy)]
enum Replace {
    New,
    Open,
    Close,
}

#[derive(Clone, Copy)]
enum Generated {
    Title,
    Color,
}

struct Generator {
    kind: Generated,
    overlay: Option<cv_core::editor::OverlayStyle>,
    at_start: bool,
    text: String,
    rgb: [u8; 3],
    duration: f64,
}

impl Generator {
    fn fields(&mut self, ui: &mut Ui, playhead: u64) {
        match self.kind {
            Generated::Title => {
                ui.heading("Add Title");
                ui.horizontal_wrapped(|ui| {
                    if ui.selectable_label(self.overlay.is_none(), "Title card").clicked() { self.overlay = None; }
                    if ui.selectable_label(self.overlay.is_some(), "Over footage").clicked() {
                        self.overlay.get_or_insert_with(Default::default);
                    }
                });
                ui.add(egui::TextEdit::multiline(&mut self.text).desired_width(f32::INFINITY).desired_rows(2).hint_text("Title text"));
            }
            Generated::Color => {
                ui.heading("Add Color");
                ui.color_edit_button_srgb(&mut self.rgb);
            }
        }
        ui.horizontal(|ui| {
            ui.label("Duration");
            ui.add(egui::DragValue::new(&mut self.duration).range(0.04..=600.0).speed(0.1).suffix(" s"));
        });
        if let Some(style) = &mut self.overlay {
            ui.label(format!("Starts at playhead {}", precise_clock(playhead)));
            captions::overlay_style(ui, style);
        } else {
            ui.horizontal(|ui| {
                ui.label("Placement");
                ui.selectable_value(&mut self.at_start, true, "Beginning");
                ui.selectable_value(&mut self.at_start, false, "End");
            });
        }
    }

    fn preview_placement(&self, playhead: u64) -> title_monitor::Placement {
        match self.overlay {
            None => title_monitor::Placement::Card,
            Some(style) => title_monitor::Placement::Over {
                id: None, style,
                range: cv_core::editor::Span { start: playhead, end: playhead.saturating_add(ticks(self.duration)) },
            },
        }
    }
}

enum OutputRow {
    Notice,
    Export,
    Collection,
}

enum Notice {
    Info(String),
    Error(String),
    MissingMedia(Id),
    ExportError(String),
}

type Probed = Vec<(PathBuf, Result<AssetInfo>)>;

struct RelinkTask {
    id: Id,
    original: PathBuf,
    result: Receiver<Result<RelinkReplacement>>,
}

struct RelinkReplacement {
    path: PathBuf,
    info: AssetInfo,
    aliases: Vec<(Id, PathBuf)>,
}

impl RelinkReplacement {
    fn already_used(&self, project: &Project, target: Id) -> bool {
        project.assets.iter().any(|asset| {
            asset.id != target && (asset.path == self.path
                || self.aliases.iter().any(|(id, path)| asset.id == *id && asset.path == *path))
        })
    }
}

fn relink_properties_differ(original: AssetInfo, candidate: AssetInfo) -> bool {
    (original.kind != AssetKind::Image && original.duration.abs_diff(candidate.duration) >= TICKS_PER_SECOND / 1_000)
        || (original.width, original.height) != (candidate.width, candidate.height)
        || matches!((original.fps_milli, candidate.fps_milli), (Some(a), Some(b)) if a != b)
}

fn relink_description(info: AssetInfo) -> String {
    let mut parts = Vec::new();
    if info.kind != AssetKind::Image { parts.push(clock(info.duration)); }
    if info.width > 0 && info.height > 0 { parts.push(format!("{} × {}", info.width, info.height)); }
    if let Some(fps) = info.fps_milli { parts.push(format!("{} fps", format_fps(fps))); }
    parts.join(" · ")
}

struct PendingRelink {
    already_used: bool,
    id: Id,
    original: PathBuf,
    replacement: RelinkReplacement,
    picture: relink_review::Picture,
}

pub struct Workbench {
    history: History,
    file: Option<PathBuf>,
    saved: Option<Project>,
    recovery: Option<recovery::Recovery>,
    unsaved: bool,
    tab: Tab,
    wiki: Wiki,
    captions: captions::Captions,
    dock: Dock,
    dock_open: bool,
    preview_expanded: bool,
    preview_focus: bool,
    preview_text_focused: bool,
    compact_preview_height: Option<f32>,
    wide_preview_height: Option<f32>,
    seek_input: Option<(String, bool)>,
    error_details: Option<String>,
    selected_asset: Option<Id>,
    selected: Option<Selection>,
    bin_lanes: bin_lanes::BinLanes,
    timeline: timeline::Timeline,
    inspector: inspector::Inspector,
    music_audition: Option<music_audition::MusicAudition>,
    playhead: u64,
    preview: preview::Preview,
    export: preview::Export,
    collection: portable::Collection,
    last_export: Option<PathBuf>,
    imports: Option<Receiver<Probed>>,
    availability: availability::Availability,
    relink_task: Option<RelinkTask>,
    pending_relink: Option<PendingRelink>,
    replace: Option<Replace>,
    close_confirmed: bool,
    generator: Option<Generator>,
    title_monitor: title_monitor::TitleMonitor,
    notice: Option<Notice>,
    revision: u64,
}

impl Default for Workbench {
    fn default() -> Self {
        let project = Project::default();
        Self {
            saved: Some(project.clone()),
            recovery: None,
            unsaved: false,
            history: History::new(project),
            file: None,
            tab: Tab::default(),
            wiki: Wiki::default(),
            captions: captions::Captions::default(),
            dock: Dock::default(),
            dock_open: false,
            preview_expanded: false,
            preview_focus: false,
            preview_text_focused: false,
            compact_preview_height: None,
            wide_preview_height: None,
            seek_input: None,
            error_details: None,
            selected_asset: None,
            selected: None,
            bin_lanes: bin_lanes::BinLanes::default(),
            timeline: timeline::Timeline::default(),
            inspector: inspector::Inspector::default(),
            music_audition: None,
            playhead: 0,
            preview: preview::Preview::default(),
            export: preview::Export::default(),
            collection: portable::Collection::default(),
            last_export: None,
            imports: None,
            availability: availability::Availability::default(),
            relink_task: None,
            pending_relink: None,
            replace: None,
            close_confirmed: false,
            generator: None,
            title_monitor: Default::default(),
            notice: None,
            revision: 0,
        }
    }
}

impl Workbench {
    pub(crate) fn with_recovery(profile: PathBuf) -> Self {
        Self { recovery: Some(recovery::Recovery::new(profile)), ..Self::default() }
    }

    pub(crate) fn poll_recovery(&mut self, ctx: &egui::Context) {
        if let Some(recovery) = &mut self.recovery {
            if let Err(error) = recovery.poll(&self.history.project, ctx) {
                self.notice = Some(Notice::Error(format!("Could not update the recovery copy: {error:#}. Save your project to keep these edits.")));
            }
        }
    }

    fn clear_recovery(&mut self) {
        if let Some(recovery) = &mut self.recovery {
            if let Err(error) = recovery.clear() {
                self.notice = Some(Notice::Error(format!("Could not clear the recovery copy: {error:#}")));
            }
        }
    }

    fn recovery_pending(&self) -> bool {
        self.recovery.as_ref().is_some_and(recovery::Recovery::awaiting_choice)
    }

    fn recovery_prompt(&mut self, ui: &mut Ui) {
        ui.heading("Recover your last edit?");
        ui.label("ClipVault found unsaved timeline changes. Recover them into a new project, then choose where to save it.");
        if let Some(Notice::Error(message)) = &self.notice {
            ui.add(egui::Label::new(RichText::new(message).color(theme::DANGER)).wrap());
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Recover Edit").clicked() {
                match self.recovery.as_mut().expect("pending recovery").restore() {
                    Ok(project) => {
                        self.open_in_workbench(project, None, true);
                        self.notice = Some(Notice::Info("Edit recovered. Choose Save Project As… to keep a named copy.".into()));
                    }
                    Err(error) => self.notice = Some(Notice::Error(format!("Could not read the recovery copy: {error:#}"))),
                }
            }
            if ui.button("Discard Recovery Copy").clicked() {
                self.notice = None;
                self.clear_recovery();
            }
        });
    }

    pub fn pause(&mut self) {
        self.preview.pause();
    }

    pub fn leave(&mut self) {
        self.preview_text_focused = false;
        self.music_audition = None;
        self.pause();
        self.timeline.suspend_waveforms();
        self.title_monitor.clear();
    }

    pub(crate) fn qa_view(&mut self, page: &str) {
        let mut project = Project::default();
        let id = project.title("Opening title".into(), 2 * TICKS_PER_SECOND).expect("fixture title");
        project.color([62; 3], 3 * TICKS_PER_SECOND).expect("fixture color");
        if matches!(page, "workbench_portrait" | "workbench_portrait_expanded" | "workbench_portrait_focus") {
            project.canvas = cv_core::editor::Canvas { width: 1080, height: 1920, fps: 25 };
        }
        *self = Self::default();
        self.saved = Some(project.clone());
        self.history = History::new(project);
        self.selected = Some(Selection::Shot(id));
        self.dock = Dock::Inspector;
        self.dock_open = matches!(page, "workbench_short_inspector" | "workbench_short_bin" | "workbench_short_bin_saved" | "workbench_short_bin_stack");
        if matches!(page, "workbench_short_bin" | "workbench_short_bin_saved" | "workbench_short_bin_stack") {
            self.dock = Dock::Media;
            let info = AssetInfo { kind: AssetKind::Audio, fps_milli: None, duration: TICKS_PER_SECOND, width: 0, height: 0 };
            self.selected_asset = Some(self.history.project.import(PathBuf::from("Synthetic cue.wav"), info).expect("fixture asset"));
            if matches!(page, "workbench_short_bin_saved" | "workbench_short_bin_stack") {
                if page == "workbench_short_bin_stack" { self.notice = Some(Notice::Info("Saved a revised highlight.cvproj".into())); }
                self.export.qa_saved(PathBuf::from("An exported film with a long descriptive filename.mp4"));
            } else {
                self.notice = Some(Notice::Error("Imported 1 file · Skipped 2 · Unsupported media".into()));
            }
        } else if page == "workbench_compact_status" {
            self.notice = Some(Notice::Info("Saved a revised highlight.cvproj".into()));
            self.export.qa_saved(PathBuf::from("An exported film with a long descriptive filename.mp4"));
        } else if page == "workbench_short_captions" {
            self.history.project.caption("Opening cue".into(), cv_core::editor::Span { start: 0, end: TICKS_PER_SECOND }).expect("fixture cue");
        }
        self.preview_expanded = matches!(page, "workbench_preview" | "workbench_short_preview"
            | "workbench_portrait_expanded" | "workbench_portrait_focus");
        self.preview_focus = page == "workbench_portrait_focus";
        self.tab = if page == "workbench_wiki" { Tab::Wiki } else { Tab::Workbench };
    }

    pub fn intercept_close(&mut self, ctx: &egui::Context) -> bool {
        if self.close_confirmed || !self.dirty() {
            return false;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.music_audition = None;
        self.pause();
        self.tab = Tab::Workbench;
        if !matches!(self.replace, Some(Replace::Close)) {
            self.notice = None;
            self.replace = Some(Replace::Close);
        }
        true
    }

    pub fn ui(&mut self, ui: &mut Ui, ctx: &Ctx, frame: &eframe::Frame) {
        self.finish_import(ui.ctx());
        self.finish_relink(ui.ctx());
        self.availability.poll(ui.ctx());
        self.export.poll();
        self.collection.poll();
        if self.tab == Tab::Workbench {
            self.preview.poll(ui.ctx(), &self.history.project, self.revision, &mut self.playhead, &mut self.availability);
        }

        let mut activity_in_header = false;
        ui.horizontal_wrapped(|ui| {
            ui.heading("Editor");
            ui.separator();
            ui.selectable_value(&mut self.tab, Tab::Workbench, "Workbench");
            ui.selectable_value(&mut self.tab, Tab::Wiki, "Wiki");
            activity_in_header = self.tab == Tab::Workbench && ui.ctx().viewport_rect().height() < 430.0
                && ui.available_rect_before_wrap().width() >= 74.0;
            if activity_in_header {
                let mut rows = self.output_rows().into_iter().flatten().peekable();
                if rows.peek().is_some() { self.activity_menu(ui, frame, rows); }
            }
        });
        ui.add_space(5.0);
        if self.tab == Tab::Wiki {
            self.leave();
            workbench_wiki::show(ui, &mut self.wiki);
            return;
        }

        if self.recovery_pending() {
            self.recovery_prompt(ui);
            return;
        }
        self.exit_preview_focus_on_escape(ui.ctx());
        let seek_bounds = ui.max_rect().intersect(ui.ctx().content_rect());
        let short = ui.ctx().viewport_rect().height() < 500.0;
        if self.waveform_open() {
            self.waveform_view(ui, ctx.accent);
        } else if self.preview_focus {
            if self.uses_portrait_workspace(ui) {
                self.portrait_workspace(ui, frame, ctx.accent, None);
            } else {
                self.focused_preview(ui, ctx.accent, false);
            }
        } else if self.preview_expanded
            && (short || (!self.history.project.captions.is_empty() && !self.uses_portrait_workspace(ui)))
        {
            self.focused_preview(ui, ctx.accent, !short);
        } else {
            self.editing_layout(ui, frame, ctx.accent, activity_in_header);
        }

        if self.seek_input.is_none() { self.shortcuts(ui, frame); }
        self.seek_dialog(ui.ctx(), seek_bounds);
        self.details_window(ui.ctx());
        self.replace_prompt(ui.ctx(), frame);
        self.relink_prompt(ui.ctx(), frame);
        self.generator_prompt(ui.ctx());
        self.caption_window(ui.ctx(), frame);
        self.music_audition_prompt(ui.ctx());
        // egui can surrender text focus before drawing the frame that receives Escape.
        self.preview_text_focused = self.preview_focus && ui.ctx().text_edit_focused();
        if self.generator.is_none() && !self.captions.open { self.title_monitor.clear(); }
    }

    fn exit_preview_focus_on_escape(&mut self, ctx: &egui::Context) {
        if !self.preview_focus || self.waveform_open() { return; }
        let dialog_open = self.seek_input.is_some() || self.error_details.is_some()
            || self.replace.is_some() || self.pending_relink.is_some()
            || self.generator.is_some() || self.music_audition.is_some() || self.captions.open;
        if dialog_open || self.preview_text_focused || ctx.text_edit_focused()
            || egui::Popup::is_any_open(ctx) || ctx.memory(|memory| memory.top_modal_layer().is_some())
        {
            return;
        }
        let pressed = ctx.input(|input| input.events.iter().any(|event| {
            matches!(event, egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, modifiers, .. }
                if !modifiers.any())
        }));
        if pressed && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.preview_focus = false;
        }
    }

    fn focused_preview(&mut self, ui: &mut Ui, accent: Color32, caption_timeline: bool) {
        let available = ui.available_size();
        let height = if caption_timeline {
            (available.y - 184.0 - ui.spacing().item_spacing.y).max(168.0)
        } else { available.y };
        let (stage, _) = ui.allocate_exact_size(egui::vec2(available.x, height), Sense::hover());
        region(ui, "editor-focus-preview", stage, |ui| self.stage_card(ui, accent));
        if caption_timeline {
            egui::ScrollArea::vertical().id_salt("expanded-caption-timeline").auto_shrink([false, false])
                .show(ui, |ui| self.timeline(ui, accent));
        } else {
            self.timeline.suspend_waveforms();
        }
    }

    fn editing_layout(&mut self, ui: &mut Ui, frame: &eframe::Frame, accent: Color32, activity_in_header: bool) {
        self.commands(ui, frame);
        let compact = ui.available_width() < COMPACT_WIDTH;
        let expanded_portrait = self.preview_expanded && self.uses_portrait_workspace(ui);
        if (compact || self.preview_expanded) && !expanded_portrait {
            ui.horizontal_wrapped(|ui| {
                if ui.selectable_label(!self.dock_open, "Timeline").clicked() { self.dock_open = false; }
                self.dock_button(ui, Dock::Media, "Media Bin");
                self.dock_button(ui, Dock::Inspector, "Inspector");
                if self.dock_open && !self.preview_expanded && ui.ctx().viewport_rect().height() < 430.0 {
                    if ui.small_button("Preview").on_hover_text("Expand the preview").clicked() { self.preview_expanded = true; }
                }
            });
        }
        if !activity_in_header { self.output_status(ui, frame); }
        ui.add_space(6.0);
        if expanded_portrait {
            self.portrait_workspace(ui, frame, accent, None);
            return;
        }
        let project = &self.history.project;
        let portrait = project.canvas.height > project.canvas.width;
        let text_rows = self.timeline.visible_text_rows(self.revision, &project.captions);
        if portrait && !compact && !self.preview_expanded && ui.available_width() < 900.0 {
            if let Some(height) = PreviewHeight::for_portrait_workspace(ui, text_rows, self.wide_preview_height) {
                self.portrait_workspace(ui, frame, accent, Some(height));
                return;
            }
        }
        let height = PreviewHeight::for_workspace(ui, compact, self.dock_open, portrait,
            text_rows, if compact { self.compact_preview_height } else { self.wide_preview_height });
        if compact && !self.preview_expanded {
            self.compact_workspace(ui, frame, accent, height);
        } else {
            egui::ScrollArea::vertical()
                .id_salt("editor-workbench")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.preview_expanded {
                        self.expanded_workspace(ui, frame, accent);
                        ui.add_space(10.0);
                    } else if let Some(height) = height {
                        self.upper(ui, frame, accent, height);
                    }
                    self.timeline(ui, accent);
                });
        }
    }

    fn commands(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        ui.horizontal_wrapped(|ui| {
            ui.menu_button("Project", |ui| {
                for (label, action) in [("New Project…", Replace::New), ("Open Project…", Replace::Open)] {
                    if ui.button(label).clicked() {
                        ui.close();
                        self.request_replace(action, frame, ui.ctx());
                    }
                }
                ui.separator();
                if ui.button("Save Project").on_hover_text("Ctrl+S").clicked() {
                    ui.close();
                    self.save(false, frame);
                }
                if ui.button("Save Project As…").on_hover_text("Ctrl+Shift+S").clicked() {
                    ui.close();
                    self.save(true, frame);
                }
                ui.separator();
                if ui.add_enabled(self.can_collect(), egui::Button::new("Collect Portable Project…"))
                    .on_hover_text("Name a new handoff folder. Example: Screening\\Festival.cvproj, with the media in Screening\\Media.")
                    .clicked()
                {
                    ui.close();
                    self.collect(frame, ui.ctx());
                }
                self.music_audition_menu(ui);
            });
            if ui.add_enabled(self.imports.is_none(), egui::Button::new("Import Media…"))
                .on_hover_text("Ctrl+I · or drop files into the Editor").clicked()
            {
                self.pick_media(frame, ui.ctx());
            }
            let can_export = self.export.idle() && self.history.project.duration() > 0;
            if ui.add_enabled(can_export, egui::Button::new("Export MP4…")).clicked() {
                self.export(frame, ui.ctx());
            }
            if ui.button("Captions…").clicked() {
                self.pause();
                self.captions.open = true;
            }
            if let Some((id, count)) = self.availability.missing_summary {
                let label = format!("Relink {count} missing {}", if count == 1 { "file" } else { "files" });
                if ui.add_enabled(self.can_relink(), egui::Button::new(label))
                    .on_hover_text("Locate a missing source used in this project").clicked()
                {
                    self.selected_asset = Some(id);
                    self.dock = Dock::Media;
                    self.dock_open = true;
                    self.relink(id, frame, ui.ctx());
                }
            }
            let name = self.file.as_deref().map(filename).unwrap_or_else(|| self.history.project.name.clone());
            let label = format!("{name}{}", if self.dirty() { " *" } else { "" });
            let details = self.file.as_ref().map_or_else(|| name.clone(), |file| {
                format!("{}\n{}", self.history.project.name, file.display())
            });
            ui.add(egui::Label::new(RichText::new(label).strong()).truncate()).on_hover_text(details);
        });
    }

    fn output_rows(&self) -> [Option<OutputRow>; 5] {
        let collection_conflict = self.collection.has_conflict() && self.export.idle();
        let primary_notice = self.imports.is_some() || self.relink_task.is_some()
            || self.notice.as_ref().is_some_and(|notice| !matches!(notice, Notice::Info(_))
                || (self.export.idle() && !self.collection.running() && !collection_conflict));
        [
            primary_notice.then_some(OutputRow::Notice),
            collection_conflict.then_some(OutputRow::Collection),
            self.export.has_status().then_some(OutputRow::Export),
            (!collection_conflict && self.collection.has_status()).then_some(OutputRow::Collection),
            (!primary_notice && self.notice.is_some()).then_some(OutputRow::Notice),
        ]
    }

    fn activity_menu(&mut self, ui: &mut Ui, frame: &eframe::Frame, rows: impl Iterator<Item = OutputRow>) {
        ui.menu_button("Activity", |ui| {
            ui.set_max_width((ui.ctx().viewport_rect().width() - 24.0).min(460.0));
            for row in rows { self.draw_output_row(ui, frame, row); }
        }).response.on_hover_text("Project activity and results");
    }

    fn output_status(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let mut rows = self.output_rows().into_iter().flatten().peekable();
        let height = 21.0;
        let rect = Rect::from_min_size(ui.next_widget_position(), egui::vec2(ui.available_width(), height));
        ui.add_space(height);
        if let Some(primary) = rows.next() {
            region(ui, "editor-activity", rect, |ui| {
                ui.spacing_mut().interact_size.y = height;
                ui.spacing_mut().button_padding.y = 1.0;
                ui.horizontal_centered(|ui| {
                    if rows.peek().is_some() {
                        self.activity_menu(ui, frame, rows);
                    }
                    self.draw_output_row(ui, frame, primary);
                });
            });
        }
    }

    fn draw_output_row(&mut self, ui: &mut Ui, frame: &eframe::Frame, row: OutputRow) {
        match row {
            OutputRow::Notice => self.notice_status(ui, frame),
            OutputRow::Export => self.export_status(ui, frame),
            OutputRow::Collection => {
                let can_retry = self.can_collect();
                if self.collection.show(ui, &mut self.error_details, can_retry) {
                    self.collect(frame, ui.ctx());
                }
            }
        }
    }

    fn can_collect(&self) -> bool {
        !self.collection.running() && self.imports.is_none() && self.can_relink()
    }

    fn collect(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        self.pause();
        self.collection.pick(frame, ctx, self.file.as_deref(), &self.history.project);
        if self.collection.running() && matches!(self.notice, Some(Notice::Info(_))) { self.notice = None; }
    }

    fn export_status(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let mut choose_export = false;
        if let Some(status) = self.export.status() {
            ui.horizontal(|ui| match status {
                preview::ExportStatus::Running(progress, name) => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
                    ui.add(egui::ProgressBar::new(progress).desired_width(104.0).show_percentage())
                        .on_hover_text(format!("Exporting {name}"));
                    if ui.button("Cancel Export").clicked() {
                        self.export.cancel();
                    }
                }
                preview::ExportStatus::Saved(path) => {
                    if ui.small_button("Dismiss").on_hover_text("Hide the export result").clicked() { self.export.clear_result(); }
                    let folder_button = if ui.ctx().viewport_rect().width() < 800.0 { "Show in folder" } else { "Open Output Folder" };
                    if ui.small_button(folder_button).on_hover_text("Open Output Folder").clicked() {
                        let mut target = std::ffi::OsString::from("/select,");
                        target.push(&path);
                        if let Err(error) = std::process::Command::new("explorer.exe").arg(target).spawn() {
                            self.notice = Some(Notice::Error(format!("Open folder: {error}")));
                        }
                    }
                    let label = format!("Exported {}", filename(&path));
                    ui.add(egui::Label::new(&label).truncate()).on_hover_text(path.display().to_string());
                }
                preview::ExportStatus::Cancelled(path) => {
                    if self.cancelled_export_status(ui, &path) {
                        self.pick_export_destination(frame, ui.ctx(), Some(&path));
                    }
                }
                preview::ExportStatus::Failed(error) => {
                    choose_export = ui.small_button("Choose new filename…").clicked();
                    if ui.small_button("Details").clicked() { self.error_details = Some(error.clone()); }
                    ui.add(egui::Label::new(RichText::new(&error).color(theme::DANGER)).truncate()).on_hover_text(error);
                }
            });
        }
        if choose_export { self.export(frame, ui.ctx()); }
    }

    fn cancelled_export_status(&mut self, ui: &mut Ui, path: &Path) -> bool {
        let name = filename(path);
        let destination = path.display().to_string();
        let can_export = self.history.project.duration() > 0;
        let controls = |ui: &mut Ui| {
            let retry = ui.add_enabled(can_export, egui::Button::new("Retry same name").small())
                .on_hover_text(format!("Export to {destination}")).clicked();
            let choose = ui.add_enabled(can_export, egui::Button::new("Choose new filename…").small())
                .on_hover_text("Open the export file picker").clicked();
            (retry, choose)
        };

        let (retry, choose) = if ui.available_width() < 420.0 {
            let menu = ui.menu_button("Export cancelled", |ui| {
                ui.set_max_width((ui.ctx().viewport_rect().width() - 24.0).min(340.0));
                ui.add(egui::Label::new(&name).wrap()).on_hover_text(&destination);
                let (retry, choose) = controls(ui);
                if retry || choose { ui.close(); }
                (retry, choose)
            });
            ui.add(egui::Label::new(RichText::new(name).color(theme::TEXT_DIM)).truncate())
                .on_hover_text(&destination);
            menu.inner.unwrap_or_default()
        } else {
            let actions = controls(ui);
            let status = format!("Export cancelled · {name}");
            ui.add(egui::Label::new(RichText::new(status).color(theme::TEXT_DIM)).truncate())
                .on_hover_text(destination);
            actions
        };
        if retry && self.prepare_export() {
            self.start_export(path.to_owned(), ui.ctx());
        }
        choose
    }

    fn notice_status(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let mut choose_export = false;
        let mut dismiss = false;
        if self.imports.is_some() {
            ui.label("Importing media…");
        } else if self.relink_task.is_some() {
            ui.label("Relinking media…");
        } else if let Some(notice) = &self.notice {
            match notice {
                Notice::MissingMedia(id) => {
                    let id = *id;
                    if let Some(asset) = self.history.project.asset(id) {
                        let name = filename(&asset.path);
                        let path = asset.path.display().to_string();
                        ui.horizontal(|ui| {
                            if ui.button("Relink Media…").clicked() { self.relink(id, frame, ui.ctx()); }
                            ui.add(egui::Label::new(format!("Missing for export: {name}")).truncate()).on_hover_text(path);
                        });
                    }
                }
                Notice::Info(message) => {
                    dismiss = ui.small_button("Dismiss").on_hover_text("Hide this notice").clicked();
                    ui.add(egui::Label::new(RichText::new(message).color(theme::TEXT_DIM)).truncate()).on_hover_text(message);
                }
                Notice::Error(message) | Notice::ExportError(message) => {
                    let export_problem = matches!(notice, Notice::ExportError(_));
                    ui.horizontal(|ui| {
                        if export_problem { choose_export = ui.small_button("Choose new filename…").clicked(); }
                        if ui.small_button("Details").clicked() { self.error_details = Some(message.clone()); }
                        ui.add(egui::Label::new(RichText::new(message.lines().next().unwrap_or(message)).color(theme::DANGER)).truncate()).on_hover_text(message);
                    });
                }
            }
        }
        if dismiss { self.notice = None; }
        if choose_export { self.export(frame, ui.ctx()); }
    }

    fn details_window(&mut self, ctx: &egui::Context) {
        let Some(message) = self.error_details.as_ref() else { return; };
        let mut open = true;
        let size = ctx.viewport_rect().size();
        egui::Window::new("Error details").open(&mut open).collapsible(false)
            .default_width((size.x - 40.0).clamp(120.0, 500.0))
            .max_height((size.y - 70.0).max(80.0)).show(ctx, |ui| {
                if ui.button("Copy details").clicked() { ctx.copy_text(message.clone()); }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add(egui::Label::new(message).selectable(true).wrap());
                });
            });
        if !open { self.error_details = None; }
    }

    fn dock_button(&mut self, ui: &mut Ui, dock: Dock, label: &str) {
        if ui.selectable_label(self.dock_open && self.dock == dock, label).clicked() {
            self.dock_open = !self.dock_open || self.dock != dock;
            self.dock = dock;
        }
    }

    fn compact_workspace(&mut self, ui: &mut Ui, frame: &eframe::Frame, accent: Color32, height: Option<PreviewHeight>) {
        if let Some(height) = height {
            let (stage, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height.visible), Sense::hover());
            region(ui, "editor-stage", stage, |ui| self.compact_stage_card(ui, accent));
            resize_preview_grip(ui, height, &mut self.compact_preview_height);
        } else if !self.dock_open || (self.history.project.duration() > 0 && ui.ctx().viewport_rect().height() >= 430.0) {
            self.compact_preview_transport(ui, accent);
        }
        if self.dock_open {
            self.timeline.suspend_waveforms();
            let (dock, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
            region(ui, "editor-compact-dock", dock, |ui| self.dock_card(ui, frame, false));
        } else {
            egui::ScrollArea::vertical().id_salt("editor-compact-timeline").auto_shrink([false, false])
                .show(ui, |ui| self.timeline(ui, accent));
        }
    }

    fn compact_preview_transport(&mut self, ui: &mut Ui, accent: Color32) {
        let narrow = ui.available_width() < 375.0;
        ui.horizontal(|ui| {
            if narrow { ui.spacing_mut().button_padding.x = 6.0; }
            let small = narrow || self.dock_open || !self.history.project.captions.is_empty();
            let thumbnail = if small { egui::vec2(50.0, 28.0) } else { egui::vec2(70.0, 40.0) };
            // Use the same space as the thumbnail so narrow transports retain their controls.
            let (mut picture, open) = ui.allocate_exact_size(thumbnail, Sense::click());
            if self.history.project.duration() > 0 {
                let meter_left = picture.right() - preview::MINI_METER_WIDTH;
                let meter = Rect::from_min_max(egui::pos2(meter_left, picture.top()), picture.right_bottom());
                picture.max.x = meter_left - 3.0;
                self.preview.mix_meter(ui, meter, true);
            }
            self.preview.picture(ui, picture, &self.history.project, accent, self.revision, self.playhead);
            open.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Expand Preview"));
            if open.on_hover_text("Expand preview").clicked() { self.preview_expanded = true; }
            let duration = self.history.project.duration();
            self.play_button(ui, duration);
            if ui.available_width() > 205.0 {
                self.frame_buttons(ui, duration);
            }
            if !narrow && ui.available_width() > 260.0 {
                if ui.small_button("Expand").clicked() { self.preview_expanded = true; }
            } else {
                let painter = ui.painter_at(picture);
                let text = painter.layout_no_wrap("Expand".into(), egui::FontId::proportional(10.0), Color32::WHITE);
                let corner = picture.right_bottom() - egui::vec2(2.0, 1.0);
                let badge = egui::Align2::RIGHT_BOTTOM.anchor_size(corner, text.size());
                painter.rect_filled(badge.expand2(egui::vec2(2.0, 0.0)), 2.0, Color32::from_black_alpha(200));
                painter.galley(badge.min, text, Color32::WHITE);
            }
            self.transport_time(ui, narrow);
        });
    }

    fn frame_buttons(&mut self, ui: &mut Ui, duration: u64) {
        self.frame_buttons_with_labels(ui, duration, false);
    }

    fn frame_buttons_with_labels(&mut self, ui: &mut Ui, duration: u64, show_labels: bool) {
        for (label, symbol, delta) in [("Previous Frame", "‹│", -1), ("Next Frame", "│›", 1)] {
            let button = ui.add_enabled(duration > 0, egui::Button::new(if show_labels { label } else { symbol }));
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, duration > 0, label));
            if button.on_hover_text(label).clicked() {
                self.step(delta, ui.ctx());
            }
        }
    }

    fn uses_portrait_workspace(&self, ui: &Ui) -> bool {
        let canvas = self.history.project.canvas;
        canvas.height > canvas.width && ui.available_width() >= COMPACT_WIDTH
            && ui.ctx().viewport_rect().height() >= 560.0
    }

    fn portrait_workspace(&mut self, ui: &mut Ui, frame: &eframe::Frame, accent: Color32, default_preview: Option<PreviewHeight>) {
        let focused = self.preview_focus;
        let available = ui.available_size();
        let gap = ui.spacing().item_spacing.x;
        let height = if let Some(preview) = &default_preview {
            preview.visible
        } else if focused {
            available.y
        } else {
            let vertical_gap = ui.spacing().item_spacing.y;
            let project = &self.history.project;
            let text_rows = self.timeline.visible_text_rows(self.revision, &project.captions);
            let remaining = |tracks| available.y - vertical_gap - timeline::height_for_tracks(ui, true, text_rows, tracks);
            // Preserve extra tracks when they fit beside a useful portrait preview.
            (1..=4).rev().map(remaining).find(|height| *height >= 345.0)
                .unwrap_or_else(|| remaining(1)).max(168.0)
        };
        let canvas = self.history.project.canvas;
        let picture_width = (height - 20.0) * canvas.width as f32 / canvas.height as f32;
        let mix_width = if self.history.project.duration() > 0 { preview::MIX_METER_WIDTH } else { 0.0 };
        let width = (picture_width + 20.0 + mix_width).clamp(180.0, available.x - 310.0 - gap);
        let (row, _) = ui.allocate_exact_size(egui::vec2(available.x, height), Sense::hover());
        let stage = Rect::from_min_size(row.min, egui::vec2(width, row.height()));
        let tools = Rect::from_min_max(stage.right_top() + egui::vec2(gap, 0.0), row.right_bottom());
        region(ui, "portrait-monitor", stage, |ui| {
            card(ui, |ui| {
                let height = ui.available_height();
                self.preview_picture(ui, accent, height);
            });
        });
        region(ui, "portrait-monitor-tools", tools, |ui| {
            card(ui, |ui| {
                if default_preview.is_some() {
                    // Keep framing tools close to the monitor without spending a row on a second scrubber.
                    ui.spacing_mut().item_spacing.y = 5.0;
                    ui.horizontal_wrapped(|ui| {
                        self.preview_size_button(ui, false);
                        self.frame_rate_menu(ui);
                        self.dock_tabs(ui);
                        if ui.available_rect_before_wrap().width() >= 72.0 {
                            ui.label(theme::small(format!("{}Ã—{}", canvas.width, canvas.height)));
                        }
                    });
                    let duration = self.history.project.duration();
                    ui.horizontal(|ui| {
                        self.play_button(ui, duration);
                        self.frame_buttons(ui, duration);
                        self.transport_time(ui, false);
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        self.preview_size_button(ui, false);
                        if !focused { self.focus_preview_button(ui); }
                        self.frame_rate_menu(ui);
                    });
                    let duration = self.history.project.duration();
                    self.preview_transport(ui, duration);
                    self.preview_scrub(ui, duration);
                }
                if self.history.project.captions.iter().any(|cue| cue.overlay.is_none()) {
                    self.caption_readout(ui, captions::ReadoutLayout::SingleLine);
                }
                if !focused {
                    ui.separator();
                    if default_preview.is_none() {
                        ui.horizontal_wrapped(|ui| self.dock_tabs(ui));
                    }
                    self.dock_contents(ui, frame);
                }
            });
        });
        if focused {
            self.timeline.suspend_waveforms();
        } else {
            let timeline = if let Some(preview) = default_preview {
                resize_preview_grip(ui, preview, &mut self.wide_preview_height);
                "portrait-workbench-timeline"
            } else { "expanded-portrait-timeline" };
            egui::ScrollArea::vertical().id_salt(timeline).auto_shrink([false, false])
                .show(ui, |ui| self.timeline(ui, accent));
        }
    }

    fn expanded_workspace(&mut self, ui: &mut Ui, frame: &eframe::Frame, accent: Color32) {
        let width = ui.available_width();
        let height = (ui.clip_rect().height() * 0.80).clamp(220.0, 565.0);
        let (stage, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
        region(ui, "editor-stage", stage, |ui| self.stage_card(ui, accent));
        if self.dock_open {
            ui.add_space(6.0);
            let (dock, _) = ui.allocate_exact_size(egui::vec2(width, 230.0), Sense::hover());
            region(ui, "editor-compact-dock", dock, |ui| self.dock_card(ui, frame, false));
        }
    }

    fn upper(&mut self, ui: &mut Ui, frame: &eframe::Frame, accent: Color32, preview: PreviewHeight) {
        let width = ui.available_width();
        let height = preview.visible;
        let (row, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
        let gap = 9.0;
        if width >= 900.0 {
            let bin_w = (width * 0.21).clamp(190.0, 268.0);
            let insp_w = (width * 0.23).clamp(226.0, 302.0);
            let bin = Rect::from_min_size(row.min, egui::vec2(bin_w, height));
            let inspector = Rect::from_min_size(egui::pos2(row.right() - insp_w, row.top()), egui::vec2(insp_w, height));
            let stage = Rect::from_min_max(bin.right_top() + egui::vec2(gap, 0.0), inspector.left_bottom() - egui::vec2(gap, 0.0));
            region(ui, "editor-bin", bin, |ui| card(ui, |ui| self.bin(ui, frame, false)));
            region(ui, "editor-stage", stage, |ui| self.stage_card(ui, accent));
            region(ui, "editor-inspector", inspector, |ui| card(ui, |ui| self.inspector(ui)));
        } else {
            let dock_w = (width * 0.36).clamp(220.0, 290.0);
            let dock = Rect::from_min_size(egui::pos2(row.right() - dock_w, row.top()), egui::vec2(dock_w, height));
            let stage = Rect::from_min_max(row.min, dock.left_bottom() - egui::vec2(gap, 0.0));
            region(ui, "editor-stage", stage, |ui| self.stage_card(ui, accent));
            region(ui, "editor-dock", dock, |ui| self.dock_card(ui, frame, true));
        }
        resize_preview_grip(ui, preview, &mut self.wide_preview_height);
    }

    fn dock_card(&mut self, ui: &mut Ui, frame: &eframe::Frame, show_switcher: bool) {
        card(ui, |ui| {
            if show_switcher {
                ui.horizontal_wrapped(|ui| self.dock_tabs(ui));
                ui.separator();
            }
            self.dock_contents(ui, frame);
        });
    }

    fn dock_tabs(&mut self, ui: &mut Ui) {
        ui.selectable_value(&mut self.dock, Dock::Media, "Media Bin");
        ui.selectable_value(&mut self.dock, Dock::Inspector, "Inspector");
    }

    fn dock_contents(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        match self.dock {
            Dock::Media => self.bin(ui, frame, true),
            Dock::Inspector => self.inspector(ui),
        }
    }

    fn compact_stage_card(&mut self, ui: &mut Ui, accent: Color32) {
        card(ui, |ui| {
            let transport_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
            let readout_height = captions::compact_readout_height(ui) + ui.spacing().item_spacing.y;
            let transcript = self.history.project.captions.iter().any(|cue| cue.overlay.is_none())
                && ui.available_height() >= 66.0 + transport_height + readout_height;
            let caption_height = if transcript { readout_height } else { 0.0 };
            let height = (ui.available_height() - transport_height - caption_height).max(42.0);
            self.preview_picture(ui, accent, height);
            if transcript { self.caption_readout(ui, captions::ReadoutLayout::Compact); }
            ui.horizontal(|ui| {
                if ui.available_width() < 360.0 { ui.spacing_mut().button_padding.x = 7.0; }
                let duration = self.history.project.duration();
                self.play_button(ui, duration);
                self.frame_buttons(ui, duration);
                if ui.button("Expand").on_hover_text("Expand Preview").clicked() { self.preview_expanded = true; }
                if ui.available_width() >= 175.0 { self.frame_rate_menu(ui); }
                self.transport_time(ui, true);
            });
        });
    }

    fn stage_card(&mut self, ui: &mut Ui, accent: Color32) {
        card(ui, |ui| {
            let duration = self.history.project.duration();
            let has_captions = self.history.project.captions.iter().any(|cue| cue.overlay.is_none());
            let focused = self.preview_focus;
            let extended = self.preview_expanded || focused;
            let compact_header = has_captions && !extended && ui.available_height() < 195.0;
            let audio_only = !self.history.project.sounds.is_empty() && self.history.project.visual_duration() == 0;
            let title = if audio_only { "Preview · Audio only" } else { "Preview" };
            let canvas = self.history.project.canvas;
            let dimensions = || theme::small(format!("{}×{}", canvas.width, canvas.height));
            let mut inline_caption = false;
            if extended {
                let short = ui.available_width() < 390.0;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(title);
                    self.preview_size_button(ui, short);
                    if !focused { self.focus_preview_button(ui); }
                    self.frame_rate_menu(ui);
                    if ui.available_rect_before_wrap().width() >= 80.0 { ui.label(dimensions()); }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.strong(title);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let short = ui.available_width() < if compact_header { 340.0 } else { 238.0 };
                        self.preview_size_button(ui, short);
                        self.frame_rate_menu(ui);
                        // Subtitle text gets the remaining header width when vertical space is limited.
                        if compact_header && ui.available_width() >= 124.0 {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                self.caption_readout(ui, captions::ReadoutLayout::Compact);
                            });
                            inline_caption = true;
                        } else if ui.available_width() >= 68.0 {
                            ui.label(dimensions());
                        }
                    });
                });
            }
            let gap = ui.spacing().item_spacing.y;
            let row_height = ui.spacing().interact_size.y;
            let split_transport = focused && ui.available_width() < 310.0;
            let transport = if split_transport {
                2.0 * row_height + gap
            } else if focused {
                row_height
            } else if ui.available_width() < 340.0 { 57.0 } else { 33.0 };
            let scrub_height = if extended { row_height + gap } else { 0.0 };
            let (readout_height, readout_minimum, readout_layout) = if focused {
                (captions::compact_readout_height(ui) + gap, 154.0, captions::ReadoutLayout::Compact)
            } else if extended {
                (row_height + gap, 154.0, captions::ReadoutLayout::SingleLine)
            } else {
                let (row, layout) = if compact_header {
                    (captions::compact_readout_height(ui), captions::ReadoutLayout::Compact)
                } else {
                    (ui.text_style_height(&egui::TextStyle::Body), captions::ReadoutLayout::SingleLine)
                };
                let height = row + gap;
                (height, 66.0 + transport + height + 5.0, layout)
            };
            let transcript = has_captions && !inline_caption && ui.available_height() >= readout_minimum;
            let caption_height = if transcript { readout_height } else { 0.0 };
            let picture_gap = if focused { gap } else { 5.0 };
            let height = (ui.available_height() - transport - scrub_height - caption_height - picture_gap).max(42.0);
            self.preview_picture(ui, accent, height);
            if transcript { self.caption_readout(ui, readout_layout); }
            if extended { self.preview_scrub(ui, duration); }
            if split_transport {
                ui.horizontal(|ui| {
                    self.play_button(ui, duration);
                    self.frame_buttons(ui, duration);
                });
                self.transport_time(ui, false);
            } else {
                self.preview_transport(ui, duration);
            }
        });
    }

    fn focus_preview_button(&mut self, ui: &mut Ui) {
        if ui.button("Focus Preview").on_hover_text("Use the workspace for the preview and playback controls").clicked() {
            self.preview_focus = true;
        }
    }

    fn preview_size_button(&mut self, ui: &mut Ui, short: bool) {
        let (action, short_label) = if self.preview_focus { ("Exit Focus", "Exit Focus") }
            else if self.preview_expanded { ("Restore Preview", "Restore") }
            else { ("Expand Preview", "Expand") };
        let button = ui.button(if short { short_label } else { action });
        button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, action));
        if button.on_hover_text(action).clicked() {
            if self.preview_focus { self.preview_focus = false; }
            else { self.preview_expanded = !self.preview_expanded; }
        }
    }

    fn preview_scrub(&mut self, ui: &mut Ui, duration: u64) {
        ui.scope(|ui| {
            ui.spacing_mut().slider_width = ui.available_width();
            let mut at = seconds(self.playhead);
            let bar = egui::Slider::new(&mut at, 0.0..=seconds(duration)).show_value(false);
            let response = ui.add_enabled(duration > 0, bar).on_hover_text("Scrub the preview");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, duration > 0, "Preview playhead"));
            if response.changed() { self.seek(ticks(at), ui.ctx()); }
        });
    }

    fn preview_transport(&mut self, ui: &mut Ui, duration: u64) {
        let show_labels = ui.available_width() >= 490.0;
        let transport = |ui: &mut Ui| {
            self.play_button(ui, duration);
            if show_labels { ui.spacing_mut().button_padding.x = 8.0; }
            self.frame_buttons_with_labels(ui, duration, show_labels);
            self.transport_time(ui, false);
        };
        if ui.available_width() >= 310.0 {
            // Keep the clock on the same line as Play and shorten its readout to fit.
            ui.horizontal(transport);
        } else {
            ui.horizontal_wrapped(transport);
        }
    }

    fn preview_picture(&mut self, ui: &mut Ui, accent: Color32, height: f32) {
        let (mut rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::click());
        let has_picture = self.history.project.duration() > 0;
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, has_picture, "Toggle preview playback"));
        if has_picture {
            let mini = rect.height() < 73.0 || rect.width() < 145.0;
            let width = if mini { preview::MINI_METER_WIDTH } else { preview::MIX_METER_WIDTH };
            let meter_left = rect.right() - width;
            let meter = Rect::from_min_max(egui::pos2(meter_left, rect.top()), rect.right_bottom());
            rect.max.x = meter_left - 3.0;
            self.preview.mix_meter(ui, meter, mini);
        }
        self.preview.picture(ui, rect, &self.history.project, accent, self.revision, self.playhead);
        if response.clicked() { self.toggle_play(ui.ctx()); }
    }

    fn caption_readout(&mut self, ui: &mut Ui, layout: captions::ReadoutLayout) {
        let project = &self.history.project;
        let fps = project.canvas.fps;
        let at = self.preview.playing_frame_time(self.revision).unwrap_or(self.playhead);
        let visible = preview_frame(at, project.duration(), fps).map_or(0, |frame| frame_tick(frame, fps));
        self.captions.readout(ui, project, self.revision, visible, layout);
    }

    fn play_button(&mut self, ui: &mut Ui, duration: u64) {
        let preparing = self.preview.preparing(self.playhead);
        let waiting_label = if ui.available_width() < 490.0 { "Load…" } else { "Preparing…" };
        let label = if preparing { waiting_label } else if self.preview.playing() { "Pause" } else { "Play" };
        let font = egui::TextStyle::Button.resolve(ui.style());
        let width = ui.fonts_mut(|fonts| fonts.layout_no_wrap(waiting_label.into(), font, Color32::WHITE).size().x)
            + 2.0 * ui.spacing().button_padding.x;
        let response = ui.add_enabled(duration > 0, egui::Button::new(label).min_size(egui::vec2(width.ceil(), 0.0)));
        let hint = if preparing {
            let progress = self.preview.preparation_progress();
            if let Some(progress) = progress {
                let track = response.rect.shrink2(egui::vec2(3.0, 2.0));
                let start = track.left_bottom();
                let end = start + egui::vec2(track.width() * progress, 0.0);
                ui.painter().line_segment([start, end], egui::Stroke::new(2.0, theme::TEXT));
            }
            let hint = match progress {
                Some(value) if value > 0.0 => format!("Preparing playback ({:.0}%) · Click or press Space to cancel", value * 100.0),
                _ => "Preparing playback · Click or press Space to cancel".into(),
            };
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &hint));
            hint
        } else { "Space".into() };
        if response.on_hover_text(hint).clicked() { self.toggle_play(ui.ctx()); }
    }

    fn frame_rate_menu(&mut self, ui: &mut Ui) {
        let original = self.history.project.canvas.fps;
        let mut fps = original;
        let source_rate = self.selected_asset.and_then(|id| self.history.project.asset(id))
            .and_then(|asset| asset.info.fps_milli);
        ui.menu_button(format!("{fps} fps"), |ui| {
            ui.label("Project frame rate");
            if let Some(rate) = source_rate {
                if [24_000, 25_000, 30_000, 60_000].contains(&rate) {
                    if ui.button(format!("Match selected source · {} fps", rate / 1000)).clicked() {
                        fps = rate / 1000;
                        ui.close();
                    }
                } else { ui.label(format!("Selected source: {} fps", format_fps(rate))); }
            }
            for value in [24, 25, 30, 60] {
                if ui.selectable_value(&mut fps, value, format!("{value} fps")).clicked() { ui.close(); }
            }
        }).response.on_hover_text("Change project frame rate");
        if fps != original {
            self.change(ui.ctx(), |p| { p.canvas.fps = fps; Ok(()) });
        }
    }

    fn transport_time(&mut self, ui: &mut Ui, compact: bool) {
        let project = &self.history.project;
        let duration = project.duration();
        let fps = project.canvas.fps;
        let frame = preview_frame(self.playhead, duration, fps);
        let position = frame.map(|frame| {
            let displayed = self.preview.playing_frame_time(self.revision)
                .map(|at| frame_number(at, fps))
                .zip(last_frame(duration, fps))
                .map(|(shown, last)| shown.min(last));
            transport_labels(self.playhead, duration, displayed.unwrap_or(frame), fps)
        });
        let style = if compact { egui::TextStyle::Small } else { egui::TextStyle::Button };
        let (label, details) = match position.as_ref() {
            Some((labels, details)) => {
                let available = ui.available_rect_before_wrap().width() - 2.0 * ui.spacing().button_padding.x - 1.0;
                let font = style.resolve(ui.style());
                let label = ui.fonts_mut(|fonts| labels.iter().find(|label| {
                    fonts.layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE).size().x <= available
                })).unwrap_or(&labels[2]);
                (label.as_str(), details.as_str())
            }
            None => ("00:00.000", "The project has no frames"),
        };
        let label = RichText::new(label).text_style(style);
        let button = ui.add_enabled(duration > 0, egui::Button::new(label).truncate());
        button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, duration > 0, details));
        if button.on_hover_text(details).clicked() { self.seek_input = Some((String::new(), true)); }
    }

    fn seek_dialog(&mut self, ctx: &egui::Context, bounds: Rect) {
        let Some((text, first)) = &mut self.seek_input else { return };
        let mut open = true;
        let mut target = None;
        let project = &self.history.project;
        let duration = project.duration();
        let fps = project.canvas.fps;
        egui::Window::new("Go to time").id(egui::Id::unique("editor-go-to-time"))
            .open(&mut open).collapsible(false).resizable(false)
            .constrain_to(bounds).anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label("Time or frame number");
                let edit = ui.add(egui::TextEdit::singleline(text).hint_text("1.88, 01:23.400 or #48").desired_width(215.0));
                if *first { edit.request_focus(); *first = false; }
                let parsed = seek_position(text, duration, fps);
                let go = ui.add_enabled(parsed.is_some(), egui::Button::new("Go"));
                if go.clicked() || ui.input(|i| i.key_pressed(Key::Enter)) { target = parsed; }
                if !text.is_empty() && parsed.is_none() {
                    if let Some(last) = last_frame(duration, fps) {
                        ui.label(format!("Enter a time up to {} or a frame from #1 to #{}.", precise_clock(duration), last + 1));
                    } else {
                        ui.label("Add a picture or sound to start the timeline.");
                    }
                }
                if let Some(last) = last_frame(duration, fps) {
                    ui.separator();
                    let last_at = frame_tick(last, fps);
                    if ui.button(format!("Last frame {} · {}", last + 1, precise_clock(last_at))).clicked() { target = Some(last_at); }
                    if ui.button(format!("End (exclusive) · {}", precise_clock(duration))).clicked() { target = Some(duration); }
                }
            });
        if let Some(at) = target { self.seek(at, ctx); }
        if target.is_some() || !open || ctx.input(|i| i.key_pressed(Key::Escape)) { self.seek_input = None; }
    }

    fn bin(&mut self, ui: &mut Ui, frame: &eframe::Frame, tabbed: bool) {
        let short_dock = self.dock_open && ui.ctx().viewport_rect().height() < 590.0 && ui.available_width() < 600.0;
        let selected = self.selected_asset.and_then(|id| self.history.project.asset(id));
        let eligible = selected.is_some_and(|asset| !self.availability.missing(asset.id));
        let audio_asset = selected.filter(|asset| asset.info.kind == AssetKind::Audio);
        // Keep the lane and placement button together in a narrow sidebar.
        let sidebar = ui.available_width() < 345.0 && !short_dock;
        let other_placement = audio_asset.is_some() && self.playhead != 0;
        let placement_in_header = sidebar && !tabbed;
        let mut add = None;
        let mut add_position = None;
        let mut relink = None;
        let relink_enabled = self.can_relink();
        let can_relink = selected.is_some() && relink_enabled;
        let relink_label = if short_dock { "Relink Media…" } else { "Relink…" };
        let mut relink_button = |ui: &mut Ui| {
            let button = ui.add_enabled(can_relink, egui::Button::new(relink_label).small());
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can_relink, "Relink Media…"));
            if button.on_hover_text("Relink the selected media file").clicked() { relink = self.selected_asset; }
        };
        let placement_menu = |ui: &mut Ui| {
            let mut start = false;
            ui.add_enabled_ui(eligible, |ui| {
                let menu = ui.menu_button("▾", |ui| {
                    if ui.button("Start at 00:00").on_hover_text("Place this sound at the beginning of the project").clicked() {
                        start = true;
                        ui.close();
                    }
                }).response;
                menu.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, eligible, "Other sound placement"));
                menu.on_hover_text("Other sound placement");
            });
            start
        };
        if !tabbed {
            ui.horizontal(|ui| {
                ui.strong("Media Bin");
                if !self.history.project.assets.is_empty() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        relink_button(ui);
                        if placement_in_header && other_placement && placement_menu(ui) {
                            add = self.selected_asset;
                            add_position = Some(0);
                        }
                    });
                }
            });
        }
        if self.history.project.assets.is_empty() {
            ui.add(egui::Label::new("Import video, images or audio, or drop files here.").wrap());
            if ui.add_enabled(self.imports.is_none(), egui::Button::new("Import Media…")).clicked() {
                self.pick_media(frame, ui.ctx());
            }
            return;
        }

        let hovered_file = ui.input(|i| !i.raw.hovered_files.is_empty());
        if hovered_file {
            ui.label("Drop files to import");
        }
        // A sidebar bin can be narrower than the compact editor even on a tall monitor.
        let compact = ui.available_width() < 345.0
            || (ui.ctx().viewport_rect().height() < 590.0 && ui.available_width() < 600.0);
        let mut lane_picker = |ui: &mut Ui| {
            if let Some(asset) = audio_asset {
                let role = self.bin_lanes.role(&self.history.project, asset.id);
                if let Some(chosen) = bin_lanes::picker(ui, asset.id, role, compact) {
                    self.bin_lanes.choose(asset.id, chosen);
                }
            }
        };
        ui.horizontal_wrapped(|ui| {
            if tabbed && sidebar {
                ui.spacing_mut().button_padding.x = 6.0;
                ui.spacing_mut().item_spacing.x = 4.0;
            }
            if compact {
                lane_picker(ui);
            }
            if audio_asset.is_some() {
                let placement_in_row = !placement_in_header && other_placement;
                let following_width: f32 = [(placement_in_row, "▾"), (tabbed, relink_label)]
                    .into_iter().filter(|(shown, _)| *shown)
                    .map(|(_, label)| bin_lanes::button_width(ui, label) + ui.spacing().item_spacing.x)
                    .sum();
                let at = self.playhead;
                if bin_lanes::add_at_playhead(ui, eligible, at, following_width).clicked() {
                    add = self.selected_asset;
                    add_position = Some(at);
                }
                if placement_in_row && placement_menu(ui) {
                    add = self.selected_asset;
                    add_position = Some(0);
                }
            } else if ui.add_enabled(eligible, egui::Button::new("Add to Timeline")).clicked() { add = self.selected_asset; }
            if tabbed { relink_button(ui); }
        });
        if !compact {
            lane_picker(ui);
        }
        ui.separator();
        let assets = &self.history.project.assets;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            egui::ScrollArea::vertical().id_salt("editor-media-list").max_height(ui.available_height().max(1.0))
                .show_rows(ui, MEDIA_ROW_HEIGHT, assets.len(), |ui, rows| {
                    for asset in &assets[rows] {
                        let missing = self.availability.missing(asset.id);
                        let response = media_row(ui, asset, self.selected_asset == Some(asset.id), missing);
                        response.dnd_set_drag_payload(timeline::BinAsset(asset.id));
                        if response.clicked() || response.drag_started() { self.selected_asset = Some(asset.id); }
                        if response.double_clicked() && !missing { add = Some(asset.id); }
                        response.context_menu(|ui| {
                            ui.set_max_width(320.0);
                            let name = filename(&asset.path);
                            let path = asset.path.display().to_string();
                            ui.add(egui::Label::new(RichText::new(&name).strong()).wrap());
                            ui.add(egui::Label::new(&path).wrap().selectable(true));
                            if ui.button("Copy filename").clicked() { ui.ctx().copy_text(name); ui.close(); }
                            if ui.button("Copy full path").clicked() { ui.ctx().copy_text(path); ui.close(); }
                            if ui.add_enabled(relink_enabled, egui::Button::new("Relink Media…")).clicked() {
                                self.selected_asset = Some(asset.id); relink = Some(asset.id); ui.close();
                            }
                        });
                    }
                });
        });

        if let Some(id) = add { self.place_asset(id, add_position, None, ui.ctx()); }
        if let Some(id) = relink { self.relink(id, frame, ui.ctx()); }
    }

    fn import_files(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        if self.imports.is_some() || files.is_empty() { return; }
        self.export.clear_result();
        self.notice = None;
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        let task = std::thread::Builder::new().name("clipvault-editor-import".into()).spawn(move || {
            let result = files.into_iter().map(|path| {
                let info = cv_media::editor::probe(&path);
                (path, info)
            }).collect();
            let _ = tx.send(result);
            wake.request_repaint();
        });
        match task {
            Ok(_) => self.imports = Some(rx),
            Err(error) => self.notice = Some(Notice::Error(format!("Could not start import: {error}"))),
        }
    }

    pub fn dropped_files(&mut self, files: Vec<PathBuf>, ctx: &egui::Context) {
        if self.tab == Tab::Workbench && !self.recovery_pending() { self.import_files(files, ctx); }
    }

    fn finish_import(&mut self, ctx: &egui::Context) {
        let Some(task) = &self.imports else { return; };
        let files = match task.try_recv() {
            Ok(files) => files,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.imports = None;
                self.notice = Some(Notice::Error("Import worker stopped".into()));
                return;
            }
        };
        self.imports = None;
        let mut errors = Vec::new();
        let mut imported_message = None;
        let mut accepted = Vec::new();
        for (path, result) in files {
            match result {
                Ok(info) => accepted.push((path, info)),
                Err(error) => {
                    let name = filename(&path);
                    let reason = error.root_cause().to_string();
                    let problem = if path.is_file() { "Unsupported or unreadable media" } else { "Missing file" };
                    errors.push(format!("{problem} · {name}. {reason}"));
                }
            }
        }
        if !accepted.is_empty() {
            let total = accepted.len();
            let before = self.history.project.assets.len();
            if let Some(first) = self.change(ctx, |project| {
                let mut first = None;
                for (path, info) in accepted {
                    let id = project.import(path, info)?;
                    if first.is_none() { first = Some(id); }
                }
                first.context("No media selected")
            }) {
                self.selected_asset = Some(first);
                let added = self.history.project.assets.len().saturating_sub(before);
                let info = match (added, total - added) {
                    (0, _) => "Already in the Media Bin.".to_owned(),
                    (n, 0) => format!("Imported {n} media {}", if n == 1 { "file" } else { "files" }),
                    (n, seen) => format!("Imported {n} · {seen} already in the Media Bin"),
                };
                imported_message = Some(info);
            }
        }
        if errors.is_empty() {
            if let Some(message) = imported_message { self.notice = Some(Notice::Info(message)); }
        } else {
            let prefix = imported_message.map_or_else(String::new, |message| format!("{message} · "));
            self.notice = Some(Notice::Error(format!("{prefix}Skipped {} · {}", errors.len(), errors.join("\n"))));
        }
    }

    fn pick_media(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        self.pause();
        if let Some(paths) = qa_driver::pick_files(|| media_dialog(frame, "Import Media").pick_files()) {
            self.import_files(paths, ctx);
        }
    }

    fn can_relink(&self) -> bool {
        self.relink_task.is_none() && self.pending_relink.is_none()
    }

    fn relink(&mut self, id: Id, frame: &eframe::Frame, ctx: &egui::Context) {
        if !self.can_relink() { return; }
        let Some(original) = self.history.project.asset(id).map(|asset| asset.path.clone()) else { return; };
        self.pause();
        if let Some(path) = qa_driver::pick_file(|| media_dialog(frame, "Relink Media").pick_file()) {
            let sources: Vec<_> = self.history.project.assets.iter()
                .filter(|asset| asset.id != id && !self.availability.missing(asset.id))
                .map(|asset| (asset.id, asset.path.clone()))
                .collect();
            let (tx, rx) = mpsc::channel();
            let wake = ctx.clone();
            let task = std::thread::Builder::new().name("clipvault-editor-relink".into()).spawn(move || {
                let result = cv_media::editor::probe(&path).map(|info| RelinkReplacement {
                    aliases: relink_aliases(&path, sources), path, info,
                });
                let _ = tx.send(result);
                wake.request_repaint();
            });
            match task {
                Ok(_) => self.relink_task = Some(RelinkTask { id, original, result: rx }),
                Err(error) => self.notice = Some(Notice::Error(format!("Could not start relink: {error}"))),
            }
        }
    }

    fn finish_relink(&mut self, ctx: &egui::Context) {
        let Some(task) = &self.relink_task else { return; };
        let id = task.id;
        let result = match task.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("Relink worker stopped")),
        };
        let original = task.original.clone();
        self.relink_task = None;
        let Some(asset) = self.history.project.asset(id).filter(|asset| asset.path == original) else { return; };
        match result {
            Ok(replacement) => {
                let already_used = replacement.already_used(&self.history.project, id);
                let renamed = filename(&original).to_lowercase() != filename(&replacement.path).to_lowercase();
                if already_used || renamed || relink_properties_differ(asset.info, replacement.info) {
                    match self.history.project.validate_relink(id, &replacement.path, replacement.info) {
                        Ok(()) => {
                            self.notice = None;
                            let picture = relink_review::Picture::start(ctx, &replacement.path, replacement.info);
                            self.pending_relink = Some(PendingRelink { id, original, replacement, already_used, picture });
                        }
                        Err(error) => self.notice = Some(Notice::Error(format!("{error:#}"))),
                    }
                } else {
                    self.apply_relink(id, replacement, ctx);
                }
            }
            Err(error) => self.notice = Some(Notice::Error(format!("Relink failed: {error:#}"))),
        }
    }

    fn relink_source_matches(&self, id: Id, original: &Path) -> bool {
        self.history.project.asset(id).is_some_and(|asset| asset.path == original)
    }

    fn apply_relink(&mut self, id: Id, replacement: RelinkReplacement, ctx: &egui::Context) {
        let name = filename(&replacement.path);
        if self.change(ctx, |project| project.relink(id, replacement.path, replacement.info)).is_some() {
            self.timeline.clear_waveforms();
            self.notice = Some(Notice::Info(format!("Relinked {name}")));
        }
    }

    fn confirm_relink(&mut self, ctx: &egui::Context) {
        if let Some(pending) = self.pending_relink.take() {
            if self.relink_source_matches(pending.id, &pending.original) {
                self.apply_relink(pending.id, pending.replacement, ctx);
            }
        }
    }

    fn relink_prompt(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.replace.is_some() || self.generator.is_some() || self.captions.open
            || self.seek_input.is_some() || self.error_details.is_some() { return; }
        let Some(pending) = &mut self.pending_relink else { return; };
        let id = pending.id;
        let Some(original) = self.history.project.asset(id).filter(|asset| asset.path == pending.original) else {
            self.pending_relink = None;
            return;
        };
        match relink_review::show(ctx, pending, original.info) {
            Some(relink_review::Decision::Accept) => self.confirm_relink(ctx),
            Some(relink_review::Decision::Retry) => {
                self.pending_relink = None;
                self.relink(id, frame, ctx);
            }
            Some(relink_review::Decision::Cancel) => self.pending_relink = None,
            None => {}
        }
    }

    fn place_asset(&mut self, id: Id, at: Option<u64>, drop_role: Option<SoundRole>, ctx: &egui::Context) {
        let Some(kind) = self.history.project.asset(id).map(|asset| asset.info.kind) else { return; };
        match (kind, drop_role) {
            (AssetKind::Audio, _) => {
                let role = drop_role.unwrap_or_else(|| self.bin_lanes.role(&self.history.project, id));
                let at = at.unwrap_or(self.playhead);
                if let Some(sound_id) = self.change(ctx, |project| project.add_sound(id, role, at)) {
                    self.bin_lanes.choose(id, role);
                    self.select_added_sound(sound_id, ctx);
                }
            }
            (_, Some(_)) => self.notice = Some(Notice::Error("Drop video and images on the Video lane".into())),
            (_, None) => {
                let index = at.map(|at| self.insertion_index(at, None));
                if let Some(id) = self.change(ctx, |project| {
                    let id = project.append(id)?;
                    if let Some(index) = index { project.move_shot(id, index)?; }
                    Ok(id)
                }) {
                    self.selected = Some(Selection::Shot(id));
                }
            }
        }
    }

    fn insertion_index(&self, at: u64, skip: Option<Id>) -> usize {
        let mut start = 0;
        let mut index = 0;
        for shot in &self.history.project.shots {
            let length = shot.range.end - shot.range.start;
            if Some(shot.id) != skip && at >= start + length / 2 {
                index += 1;
            }
            start += length;
        }
        index
    }

    fn toggle_play(&mut self, ctx: &egui::Context) {
        if self.history.project.duration() == 0 { return; }
        if self.preview.playing() {
            self.seek(self.displayed_or_playhead(), ctx);
        } else {
            if self.playhead >= self.history.project.duration() { self.playhead = 0; }
            self.preview.start(ctx, &self.history.project, self.revision, self.playhead);
        }
    }

    fn seek(&mut self, tick: u64, ctx: &egui::Context) {
        self.playhead = tick.min(self.history.project.duration());
        self.preview.seek(ctx, &self.history.project, self.revision, self.playhead);
    }

    fn step(&mut self, delta: i64, ctx: &egui::Context) {
        let project = &self.history.project;
        let at = self.displayed_or_playhead();
        self.seek(step_target(at, project.duration(), project.canvas.fps, delta), ctx);
    }

    fn displayed_or_playhead(&self) -> u64 {
        let fps = self.history.project.canvas.fps;
        self.preview.playing_frame_time(self.revision)
            .map_or(self.playhead, |at| frame_tick(frame_number(at, fps), fps))
    }

    fn dirty(&self) -> bool {
        self.unsaved
    }

    fn change<T>(&mut self, ctx: &egui::Context, edit: impl FnOnce(&mut Project) -> Result<T>) -> Option<T> {
        match self.history.edit(edit) {
            Ok(result) => {
                self.changed(ctx);
                Some(result)
            }
            Err(error) => {
                self.notice = Some(Notice::Error(format!("{error:#}")));
                None
            }
        }
    }

    fn track_unsaved(&mut self, ctx: &egui::Context) {
        self.unsaved = self.saved.as_ref() != Some(&self.history.project);
        if self.unsaved {
            if let Some(recovery) = &mut self.recovery { recovery.edited(ctx); }
        } else {
            self.clear_recovery();
        }
    }

    fn changed(&mut self, ctx: &egui::Context) {
        self.notice = None;
        self.music_audition = None;
        self.track_unsaved(ctx);
        self.revision = self.revision.wrapping_add(1);
        let project = &self.history.project;
        self.playhead = self.playhead.min(project.duration());
        self.selected = self.selected.filter(|selection| match selection {
            Selection::Shot(id) => project.shots.iter().any(|shot| shot.id == *id),
            Selection::Sound(id) => project.sounds.iter().any(|sound| sound.id == *id),
        });
        self.selected_asset = self.selected_asset.filter(|&id| project.asset(id).is_some());
        self.bin_lanes.retain(project);
        self.availability.sync(&project.assets);
        self.preview.invalidate(ctx);
    }

    fn undo(&mut self, ctx: &egui::Context) {
        if self.history.undo() { self.changed(ctx); }
    }

    fn redo(&mut self, ctx: &egui::Context) {
        if self.history.redo() { self.changed(ctx); }
    }

    fn request_replace(&mut self, action: Replace, frame: &eframe::Frame, ctx: &egui::Context) {
        self.pause();
        if self.dirty() {
            self.notice = None;
            self.replace = Some(action);
        } else {
            self.replace_project(action, frame, ctx);
        }
    }

    fn replace_project(&mut self, action: Replace, frame: &eframe::Frame, ctx: &egui::Context) {
        let (project, path) = match action {
            Replace::Close => {
                self.clear_recovery();
                self.close_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            Replace::New => (Project::default(), None),
            Replace::Open => {
                let Some(path) = qa_driver::pick_file(|| {
                    project_dialog(frame, "Open Project", self.file.as_deref()).pick_file()
                }) else { return; };
                let selected = self.recovery.as_ref().map_or(Ok(()), |recovery| recovery.check_user_destination(&path));
                match selected.and_then(|_| Project::load(&path)) {
                    Ok(project) => (project, Some(path)),
                    Err(error) => {
                        self.notice = Some(Notice::Error(format!("Could not open project: {error:#}")));
                        return;
                    }
                }
            }
        };
        self.open_in_workbench(project, path, false);
        self.clear_recovery();
    }

    fn open_in_workbench(&mut self, project: Project, path: Option<PathBuf>, recovered: bool) {
        self.saved = (!recovered).then(|| project.clone());
        self.unsaved = recovered;
        self.history = History::new(project);
        self.availability.sync(&self.history.project.assets);
        self.availability.refresh();
        self.file = path;
        self.selected = None;
        self.selected_asset = None;
        self.bin_lanes = bin_lanes::BinLanes::default();
        self.playhead = 0;
        self.imports = None;
        self.relink_task = None;
        self.pending_relink = None;
        self.inspector = inspector::Inspector::default();
        self.music_audition = None;
        self.captions = captions::Captions::default();
        self.seek_input = None;
        self.error_details = None;
        self.generator = None;
        self.collection.clear_result();
        self.export.clear_result();
        self.last_export = None;
        self.timeline.reset();
        self.notice = None;
        self.revision = self.revision.wrapping_add(1);
        self.preview.reset();
    }

    fn replace_prompt(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let Some(action) = self.replace else { return; };
        let modal = egui::Modal::new(egui::Id::unique("editor-unsaved")).show(ctx, |ui| {
            ui.set_width(255.0);
            ui.heading("Save changes?");
            if let Some(file) = &self.file {
                ui.add(egui::Label::new(RichText::new(filename(file)).strong()).wrap());
                if let Some(folder) = file.parent().filter(|folder| !folder.as_os_str().is_empty()) {
                    ui.label("Project folder");
                    egui::ScrollArea::vertical()
                        .id_salt(("editor-unsaved-location", file))
                        .max_height(125.0)
                        .stick_to_bottom(true)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(folder.display().to_string()).wrap().selectable(true));
                        });
                }
            } else {
                ui.add(egui::Label::new(RichText::new(&self.history.project.name).strong()).wrap());
                ui.label("Unsaved project. Choose a file location when saving.");
            }
            let closing = matches!(action, Replace::Close);
            if let Some(Notice::Error(error)) = &self.notice {
                ui.add(egui::Label::new(RichText::new(error).color(theme::DANGER)).wrap());
            }
            ui.horizontal_wrapped(|ui| {
                let save = if closing { "Save and Close" } else { "Save and Continue" };
                if ui.button(save).clicked() && self.save(false, frame) {
                    self.replace = None;
                    self.replace_project(action, frame, ctx);
                }
                if ui.button("Discard Changes").clicked() {
                    self.replace = None;
                    self.replace_project(action, frame, ctx);
                }
                if ui.button("Cancel").clicked() { self.replace = None; }
            });
        });
        if modal.should_close() { self.replace = None; }
    }

    fn save(&mut self, as_new: bool, frame: &eframe::Frame) -> bool {
        self.pause();
        let result = self.save_project(as_new, frame);
        match result {
            Ok(Some(path)) => {
                self.notice = Some(Notice::Info(format!("Saved {}", filename(&path))));
                self.saved = Some(self.history.project.clone());
                self.unsaved = false;
                self.file = Some(path);
                self.clear_recovery();
                true
            }
            Ok(None) => false,
            Err(error) => {
                self.notice = Some(Notice::Error(format!("Could not save project: {error:#}")));
                false
            }
        }
    }

    fn save_project(&self, as_new: bool, frame: &eframe::Frame) -> Result<Option<PathBuf>> {
        if let Some(path) = self.file.as_ref().filter(|_| !as_new) {
            self.history.project.save(path)?;
            return Ok(Some(path.clone()));
        }
        let Some(path) = qa_driver::save_file(|| {
            project_dialog(frame, "Save Project As", self.file.as_deref())
                .set_file_name(format!("{}.{}", safe_name(&self.history.project.name), PROJECT_EXTENSION))
                .save_file()
        }) else { return Ok(None); };
        let path = extension(path, PROJECT_EXTENSION)?;
        if let Some(recovery) = &self.recovery {
            recovery.check_user_destination(&path)?;
        }
        preview::create_new(&path, |staging| self.history.project.save(staging))?;
        Ok(Some(path))
    }

    fn prepare_export(&mut self) -> bool {
        if !self.export.idle() || self.history.project.duration() == 0 {
            return false;
        }
        self.pause();
        let project = &self.history.project;
        let pictures = project.shots.iter().filter_map(|shot| match shot.source {
            cv_core::editor::Source::Asset(id) => Some(id), _ => None,
        });
        if let Some(id) = pictures.chain(project.sounds.iter().map(|sound| sound.asset))
            .find(|&id| self.availability.missing(id))
        {
            self.export.clear_result();
            self.selected_asset = Some(id);
            self.dock = Dock::Media;
            self.dock_open = true;
            self.notice = Some(Notice::MissingMedia(id));
            return false;
        }
        true
    }

    fn export(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        self.pick_export_destination(frame, ctx, None);
    }

    fn pick_export_destination(&mut self, frame: &eframe::Frame, ctx: &egui::Context, alternate_for: Option<&Path>) {
        if !self.prepare_export() { return; }
        let projects = cv_core::paths::data_dir();
        let previous = alternate_for.or(self.last_export.as_deref());
        let folder = previous.or(self.file.as_deref()).and_then(Path::parent).unwrap_or(&projects);
        let preferred = previous.map(Path::to_owned).unwrap_or_else(|| folder.join(format!("{}.mp4", safe_name(&self.history.project.name))));
        let Some(path) = qa_driver::save_file(|| {
            rfd::FileDialog::new().set_parent(frame).set_title("Export MP4")
                .set_directory(folder).add_filter("MP4 video", &["mp4"])
                .set_file_name(suggest_output(&preferred, |p| Some(p) == alternate_for || p.exists())).save_file()
        }) else {
            self.notice = Some(Notice::Info("Export cancelled before rendering.".into()));
            return;
        };
        self.start_export(path, ctx);
    }

    fn start_export(&mut self, path: PathBuf, ctx: &egui::Context) {
        let result = extension(path, "mp4").and_then(|path| {
            self.last_export = Some(path.clone());
            self.export.start(ctx, self.history.project.clone(), path)
        });
        self.notice = result.err().map(|error| Notice::ExportError(format!("Could not export: {error:#}")));
    }

    fn start_generator(&mut self, kind: Generated) {
        self.pause();
        self.generator = Some(Generator { kind, overlay: None, at_start: self.playhead == 0, text: "Title".into(), rgb: [38; 3], duration: 2.0 });
    }

    fn generator_prompt(&mut self, ctx: &egui::Context) {
        let Some(draft) = &mut self.generator else { return; };
        let mut accept = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("editor-generator")).show(ctx, |ui| {
            let title = matches!(draft.kind, Generated::Title);
            let wide = title && ctx.content_rect().width() >= 740.0;
            let limit = if wide { 730.0 } else { 355.0 };
            ui.set_width((ctx.content_rect().width() - 40.0).clamp(150.0, limit));
            let before = ui.next_widget_position().y;
            if title && !wide {
                self.title_monitor.show(ui, &self.history.project, self.revision,
                    &draft.text, draft.preview_placement(self.playhead));
            }
            let monitor_height = ui.next_widget_position().y - before;
            egui::ScrollArea::vertical().id_salt("editor-generator-fields")
                .max_height((ctx.content_rect().height() - 90.0 - monitor_height).max(32.0))
                .auto_shrink([false, true]).show(ui, |ui| {
                    if wide {
                        ui.columns(2, |columns| {
                            draft.fields(&mut columns[0], self.playhead);
                            self.title_monitor.show(&mut columns[1], &self.history.project, self.revision,
                                &draft.text, draft.preview_placement(self.playhead));
                        });
                    } else {
                        draft.fields(ui, self.playhead);
                    }
                });
            ui.horizontal(|ui| {
                let valid = matches!(draft.kind, Generated::Color) || !draft.text.trim().is_empty();
                accept = ui.add_enabled(valid, egui::Button::new("Add to Timeline"))
                    .on_disabled_hover_text("Enter the title text first.").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel || modal.should_close() { self.generator = None; }
        if accept {
            let Some(draft) = self.generator.take() else { return; };
            let duration = ticks(draft.duration);
            if let Some(style) = draft.overlay {
                let at = self.playhead;
                let range = cv_core::editor::Span { start: at, end: at.saturating_add(duration) };
                if self.change(ctx, |p| p.timed_text(draft.text, range, Some(style))).is_some() {
                    self.seek(at, ctx);
                    self.notice = Some(Notice::Info("Title added. Double-click it in the text lane to edit.".into()));
                }
                return;
            }
            if let Some(id) = self.change(ctx, |project| {
                let id = match draft.kind {
                    Generated::Title => project.title(draft.text, duration)?,
                    Generated::Color => project.color(draft.rgb, duration)?,
                };
                if draft.at_start { project.move_shot(id, 0)?; }
                Ok(id)
            }) {
                self.selected = Some(Selection::Shot(id));
                let at = self.history.project.shot_start(id).unwrap_or(0);
                self.seek(at, ctx);
            }
        }
    }

    fn shortcuts(&mut self, ui: &Ui, frame: &eframe::Frame) {
        if self.replace.is_some() || self.pending_relink.is_some()
            || self.generator.is_some() || self.music_audition.is_some() || self.captions.open || ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        use egui::Modifiers;
        let ctx = ui.ctx();
        for (modifiers, key) in [
            (Modifiers::COMMAND | Modifiers::SHIFT, Key::S),
            (Modifiers::COMMAND, Key::S),
            (Modifiers::COMMAND, Key::O),
            (Modifiers::COMMAND, Key::N),
            (Modifiers::COMMAND, Key::I),
            (Modifiers::COMMAND | Modifiers::SHIFT, Key::Z),
            (Modifiers::COMMAND, Key::Z),
            (Modifiers::COMMAND, Key::Y),
            (Modifiers::NONE, Key::Space),
            (Modifiers::NONE, Key::Comma),
            (Modifiers::NONE, Key::Period),
            (Modifiers::NONE, Key::S),
            (Modifiers::NONE, Key::Delete),
        ] {
            if !ctx.input_mut(|input| input.consume_key(modifiers, key)) { continue; }
            match key {
                Key::S if modifiers.shift => { self.save(true, frame); }
                Key::S if modifiers.command => { self.save(false, frame); }
                Key::O => self.request_replace(Replace::Open, frame, ctx),
                Key::N => self.request_replace(Replace::New, frame, ctx),
                Key::I => self.pick_media(frame, ctx),
                Key::Z if modifiers.shift => self.redo(ctx),
                Key::Z => self.undo(ctx),
                Key::Y => self.redo(ctx),
                Key::Space => self.toggle_play(ctx),
                Key::Comma => self.step(-1, ctx),
                Key::Period => self.step(1, ctx),
                Key::S => self.split(ctx),
                Key::Delete => self.remove_selection(ctx),
                _ => {}
            }
        }
    }
}

fn card(ui: &mut Ui, draw: impl FnOnce(&mut Ui)) {
    let size = ui.available_size();
    egui::Frame::NONE.fill(theme::SURFACE).corner_radius(7)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .inner_margin(Margin::same(9)).show(ui, |ui| {
            ui.set_min_size((size - egui::vec2(20.0, 20.0)).max(Vec2::ZERO));
            draw(ui);
        });
}

fn seek_position(text: &str, duration: u64, fps: u32) -> Option<u64> {
    if let Some(number) = text.trim().strip_prefix('#') {
        let index = number.trim().parse::<u64>().ok()?.checked_sub(1)?;
        return (index <= last_frame(duration, fps)?).then(|| frame_tick(index, fps));
    }
    parse_time(text).map(ticks).filter(|&at| at <= duration)
}

fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim().trim_end_matches('s').trim();
    let parts: Vec<_> = text.split(':').collect();
    if parts.is_empty() || parts.len() > 3 { return None; }
    let mut total = 0.0;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit() || (c == b'.' && i + 1 == parts.len())) {
            return None;
        }
        let value: f64 = part.parse().ok()?;
        if !value.is_finite() || (i > 0 && value >= 60.0) { return None; }
        total = 60.0 * total + value;
    }
    total.is_finite().then_some(total)
}

fn format_fps(milli: u32) -> String {
    format!("{:.3}", f64::from(milli) / 1000.0).trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn resize_preview_grip(ui: &mut Ui, height: PreviewHeight, preference: &mut Option<f32>) {
    let (grip, drag) = ui.allocate_exact_size(egui::vec2(ui.available_width(), PREVIEW_DIVIDER_HEIGHT), Sense::click_and_drag());
    remember_interaction_rect(ui, "workbench_preview_divider", grip);
    let drag = drag.on_hover_cursor(egui::CursorIcon::ResizeVertical)
        .on_hover_text("Drag to resize the preview. Double-click to reset.");
    ui.painter().hline(grip.x_range(), grip.center().y, egui::Stroke::new(1.0, theme::BORDER));
    let handle = egui::Rect::from_center_size(grip.center(), egui::vec2(38.0, 3.0));
    ui.painter().rect_filled(handle, 2.0, if drag.hovered() || drag.dragged() { theme::TEXT } else { theme::TEXT_FAINT });
    if drag.double_clicked() { *preference = None; }
    else if drag.dragged() {
        *preference = Some((height.visible + drag.drag_delta().y).clamp(height.minimum, height.maximum));
    }
}

fn media_row(ui: &mut Ui, asset: &Asset, selected: bool, missing: bool) -> egui::Response {
    let name = filename(&asset.path);
    let (kind, icon) = match asset.info.kind {
        AssetKind::Video => ("Video", theme::icon::PLAY),
        AssetKind::Image => ("Still image", theme::icon::LIBRARY),
        AssetKind::Audio => ("Audio", theme::icon::VOLUME),
    };
    let meta = if missing {
        format!("{kind} · Missing")
    } else if asset.info.kind == AssetKind::Image {
        kind.to_owned()
    } else if let Some(fps) = asset.info.fps_milli {
        format!("{kind} · {} · {} fps", clock(asset.info.duration), format_fps(fps))
    } else {
        format!("{kind} · {}", clock(asset.info.duration))
    };
    let response = ui.push_id(asset.id, |ui| {
        let size = egui::vec2(ui.available_width(), MEDIA_ROW_HEIGHT);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, format!("{name}, {meta}")));
        let painter = ui.painter_at(rect);
        let fill = if selected { theme::SURFACE3 } else if response.hovered() { theme::SURFACE2 } else { Color32::TRANSPARENT };
        let border = if response.has_focus() { egui::Stroke::new(1.5, theme::TEXT) } else { egui::Stroke::NONE };
        painter.rect(rect, 5.0, fill, border, egui::StrokeKind::Inside);
        painter.text(rect.left_center() + egui::vec2(14.0, 0.0), egui::Align2::CENTER_CENTER, icon,
            egui::FontId::new(14.0, theme::icons_family()), theme::TEXT_DIM);
        let x = rect.left() + 27.0;
        let mut text = egui::text::LayoutJob::simple(name, egui::FontId::proportional(13.0), theme::TEXT,
            (rect.right() - x - 4.0).max(1.0));
        text.wrap.max_rows = 1;
        text.wrap.break_anywhere = true;
        painter.galley(egui::pos2(x, rect.top() + 3.0), painter.layout_job(text), theme::TEXT);
        painter.text(egui::pos2(x, rect.bottom() - 3.0), egui::Align2::LEFT_BOTTOM, &meta,
            egui::FontId::proportional(10.5), theme::TEXT_DIM);
        response
    }).inner;
    response.on_hover_text(format!("{meta}\n{}\nRight-click for the full filename and file actions.", asset.path.display()))
}

fn project_dialog(frame: &eframe::Frame, title: &str, current: Option<&Path>) -> rfd::FileDialog {
    let base = cv_core::paths::data_dir();
    rfd::FileDialog::new().set_parent(frame).set_title(title)
        .set_directory(current.and_then(Path::parent).unwrap_or(&base))
        .add_filter("ClipVault Project", &[PROJECT_EXTENSION])
}

fn relink_aliases(replacement: &Path, sources: Vec<(Id, PathBuf)>) -> Vec<(Id, PathBuf)> {
    let Ok(replacement) = replacement.canonicalize() else { return Vec::new(); };
    sources.into_iter().filter(|(_, path)| path.canonicalize().is_ok_and(|source| source == replacement)).collect()
}

fn media_dialog(frame: &eframe::Frame, title: &str) -> rfd::FileDialog {
    rfd::FileDialog::new().set_parent(frame).set_title(title)
        .add_filter("Editor media", &["mp4", "m4v", "mov", "wav", "mp3", "png", "jpg", "jpeg"])
        .add_filter("All files", &["*"])
}

fn extension(path: PathBuf, expected: &str) -> Result<PathBuf> {
    match path.extension() {
        None => Ok(path.with_extension(expected)),
        Some(ext) if ext.eq_ignore_ascii_case(expected) => Ok(path),
        _ => bail!("Use a .{expected} filename"),
    }
}

fn filename(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

fn suggest_output(path: &Path, occupied: impl Fn(&Path) -> bool) -> String {
    if !occupied(path) { return filename(path); }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let (base, first) = stem.strip_suffix(')').and_then(|text| text.rsplit_once(" ("))
        .and_then(|(base, number)| Some((base, number.parse::<u32>().ok()?.checked_add(1)?)))
        .unwrap_or((&stem, 2));
    for version in first..first.saturating_add(1000) {
        let name = format!("{base} ({version}).mp4");
        if !occupied(&path.with_file_name(&name)) { return name; }
    }
    format!("{base} {}.mp4", chrono::Local::now().format("%Y%m%d-%H%M%S"))
}

fn safe_name(name: &str) -> String {
    let name: String = name.chars().take(80).map(|c| {
        if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }
    }).collect();
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() { "ClipVault Edit".into() } else { name.into() }
}

fn ticks(seconds: f64) -> u64 {
    (seconds * TICKS_PER_SECOND as f64).round() as u64
}

fn seconds(tick: u64) -> f64 {
    tick as f64 / TICKS_PER_SECOND as f64
}

fn clock(tick: u64) -> String {
    let ms = tick / (TICKS_PER_SECOND / 1000);
    if ms >= 3_600_000 {
        format!("{}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    } else {
        format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
    }
}

fn precise_clock(tick: u64) -> String {
    let mut label = clock(tick);
    let sub_ms = tick % (TICKS_PER_SECOND / 1000);
    if sub_ms > 0 {
        let digits = format!("{sub_ms:04}");
        label.push_str(digits.trim_end_matches('0'));
    }
    label
}

fn transport_labels(at: u64, duration: u64, frame: u64, fps: u32) -> ([String; 3], String) {
    let position = precise_clock(at);
    let end = precise_clock(duration);
    let frame_at = precise_clock(frame_tick(frame, fps));
    let frame = frame + 1;
    if at >= duration {
        ([
            format!("End {end} · Last frame {frame} at {frame_at}"),
            format!("End {end} · Last #{frame}"),
            format!("End · Last #{frame}"),
        ], format!("Go to time…\nProject end (exclusive) {end}\nLast frame {frame} at {frame_at}"))
    } else {
        ([
            format!("{position} / {end} · Frame {frame}"),
            format!("{position} · Frame {frame}"),
            format!("{position} · #{frame}"),
        ], format!("Go to time…\nPlayhead {position}\nPreview frame {frame} at {frame_at}\nProject end (exclusive) {end}"))
    }
}

fn step_target(at: u64, duration: u64, fps: u32, delta: i64) -> u64 {
    let Some(last) = last_frame(duration, fps) else { return 0 };
    if at >= duration {
        return if delta < 0 { frame_tick(last, fps) } else { duration };
    }
    let frame = preview_frame(at, duration, fps).unwrap_or(last).saturating_add_signed(delta);
    if frame > last { duration } else { frame_tick(frame, fps) }
}

fn role_name(role: SoundRole) -> &'static str {
    match role {
        SoundRole::Music => "Music",
        SoundRole::Voice => "Voice",
        SoundRole::Effect => "Effects",
    }
}

#[cfg(test)]
mod workbench_tests {
    use super::*;

    #[test]
    fn preview_budget_reserves_tracks_and_keeps_a_manual_height_across_resize() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx, theme::TEXT, 1.0);
        let mut budget = None;
        let mut measure = |viewport: Vec2, body: Vec2, compact, portrait, text_rows, preference| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, viewport);
            let body = Rect::from_min_size(egui::pos2(90.0, viewport.y - body.y - 16.0), body);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                region(ui, "preview-budget", body, |ui| {
                    budget = PreviewHeight::for_workspace(ui, compact, false, portrait, text_rows, preference);
                    if let Some(height) = &budget {
                        let tracks = if compact || preference.is_some() { 1 } else { 4 };
                        assert!(height.visible + PREVIEW_DIVIDER_HEIGHT + 2.0 * ui.spacing().item_spacing.y
                            + timeline::height_for_tracks(ui, portrait, text_rows, tracks) <= ui.available_height());
                    }
                });
            });
            output.textures_delta.clear();
            budget.take()
        };

        let viewport = egui::vec2(1048.0, 680.0);
        let body = egui::vec2(838.0, 542.0);
        let portrait = measure(viewport, body, false, true, 0, None).expect("portrait preview");
        assert!(portrait.visible >= 250.0);
        let wider = measure(egui::vec2(1250.0, 680.0), egui::vec2(1040.0, 542.0), false, true, 0, None).unwrap();
        assert_eq!(wider.visible, portrait.visible, "the portrait toolbar should still fit in one row");
        let enlarged = measure(viewport, body, false, true, 0, Some(portrait.visible + 30.0)).unwrap();
        assert!(enlarged.visible > portrait.visible);

        let room = egui::vec2(960.0, 625.0);
        let empty = measure(viewport, room, false, false, 0, None).unwrap();
        let first_title = measure(viewport, room, false, false, 1, None).unwrap();
        assert_eq!(empty.visible, first_title.visible, "adding the first title moved the timeline");
        let overlapping = measure(viewport, room, false, false, 2, None).unwrap();
        assert!(overlapping.visible <= first_title.visible);

        let narrow = egui::vec2(608.0, 520.0);
        let body = egui::vec2(510.0, 315.0);
        let full = measure(narrow, body, true, false, 0, Some(155.0)).expect("full compact preview");
        assert_eq!(full.visible, 155.0);
        let clipped = measure(narrow, egui::vec2(510.0, 280.0), true, false, 0, Some(155.0)).unwrap();
        assert_eq!(clipped.visible, clipped.maximum);
        assert!(clipped.visible < full.visible, "a banner uses preview space, rather than covering the timeline");
        let restored = measure(narrow, body, true, false, 0, Some(155.0)).unwrap();
        assert_eq!(restored.visible, full.visible);

        let short = egui::vec2(500.0, 384.0);
        assert!(measure(short, egui::vec2(402.0, 230.0), true, false, 2, Some(155.0)).is_none());
    }

    #[test]
    fn seek_dialog_centers_on_the_work_surface_and_keeps_keyboard_focus() {
        for (viewport, sidebar) in [(egui::vec2(705.0, 486.0), 62.0), (egui::vec2(1300.0, 740.0), 174.0)] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            theme::apply(&ctx, theme::TEXT, 1.0);
            let screen = Rect::from_min_size(egui::Pos2::ZERO, viewport);
            let work_surface = Rect::from_min_max(egui::pos2(sidebar + 18.0, 48.0), screen.max - egui::vec2(18.0, 14.0));
            let mut editor = Workbench::default();
            editor.history.project.canvas.fps = 24;
            editor.history.project.color([42; 3], 3 * TICKS_PER_SECOND).unwrap();
            editor.seek_input = Some((String::new(), true));
            let mut frame = |events| {
                let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| editor.seek_dialog(ui.ctx(), work_surface));
                output.textures_delta.clear();
            };
            frame(Vec::new());
            frame(vec![egui::Event::Text("#48".to_owned())]);
            let rect = ctx.memory(|memory| memory.area_rect(egui::Id::unique("editor-go-to-time"))).unwrap();
            assert!(work_surface.contains_rect(rect));
            assert!(rect.center().distance(work_surface.center()) < 2.0, "{rect:?} is off-center in {work_surface:?}");
            frame(vec![egui::Event::Key {
                key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
            }]);
            assert!(editor.seek_input.is_none(), "the initially focused text field should accept Enter");
            assert_eq!(editor.playhead, frame_tick(47, 24));
        }
    }

    #[test]
    fn go_to_a_numbered_frame_uses_the_visible_one_based_clock() {
        for fps in [24, 25, 30, 60] {
            let duration = 3 * TICKS_PER_SECOND;
            let last = 3 * u64::from(fps);
            assert_eq!(seek_position("#1", duration, fps), Some(0));
            assert_eq!(seek_position(&format!("#{last}"), duration, fps), Some(frame_tick(last - 1, fps)));
            assert_eq!(seek_position(&format!("#{}", last + 1), duration, fps), None);
            assert_eq!(seek_position("3.00", duration, fps), Some(duration));
            for invalid in ["#0", "#1.5", "#", "#18446744073709551615"] {
                assert_eq!(seek_position(invalid, duration, fps), None);
            }
        }
        assert_eq!(seek_position("#1", 0, 30), None);
    }

    #[test]
    fn accepts_seconds_and_clock_values() {
        assert_eq!(parse_time("1:23.400"), Some(83.4));
        assert_eq!(parse_time("1.880 s"), Some(1.88));
        assert_eq!(parse_time("1:00:01.25"), Some(3601.25));
        assert_eq!(parse_time("1:60"), None);
        assert_eq!(parse_time("-3"), None);
    }

    #[test]
    fn frame_steps_keep_the_project_end_separate_from_the_last_picture() {
        use TICKS_PER_SECOND as S;
        let end = 15 * S / 2;
        for (fps, number, time) in [
            (24, 180, "00:07.4583333"),
            (25, 188, "00:07.480"),
            (30, 225, "00:07.4666667"),
            (60, 450, "00:07.4833333"),
        ] {
            assert_eq!(preview_frame(end, end, fps), Some(number - 1));
            let last = frame_tick(number - 1, fps);
            let previous = frame_tick(number - 2, fps);
            assert_eq!(precise_clock(last), time);
            assert_eq!(parse_time(time).map(ticks), Some(last));
            assert_eq!(step_target(end, end, fps, -1), last);
            assert_eq!(step_target(end, end, fps, 1), end);
            assert_eq!(step_target(last, end, fps, -1), previous);
            assert_eq!(step_target(last, end, fps, 1), end);
            assert_eq!(step_target(previous, end, fps, 1), last);

            let (wide, details) = transport_labels(end, end, number - 1, fps);
            assert!(wide[0].contains(&format!("Last frame {number} at {time}")));
            assert!(wide[2].contains(&format!("End · Last #{number}")));
            assert!(details.contains("Project end (exclusive) 00:07.500"));
        }
        assert_eq!(preview_frame(0, 0, 30), None);
        assert_eq!(step_target(0, 1, 30, 1), 1);
        let fractional_end = frame_tick(2, 30);
        assert_eq!(step_target(fractional_end, fractional_end, 30, -1), frame_tick(1, 30));
        let cut = 55 * S / 10;
        let before = cut - S / 1000;
        assert_eq!(preview_frame(before, end, 30), Some(164));
        assert_eq!(preview_frame(cut - 1, end, 30), Some(164));
        assert_eq!(preview_frame(cut, end, 30), Some(165));
        assert_eq!(step_target(before, end, 30, -1), frame_tick(163, 30));
        assert_eq!(step_target(before, end, 30, 1), cut);
    }

    #[test]
    fn frame_feedback_fits_compact_and_wide_editor_previews() {
        let mut editor = Workbench::default();
        let end = 15 * TICKS_PER_SECOND / 2;
        editor.history.project.canvas.fps = 30;
        editor.history.project.color([24; 3], end).unwrap();
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        for scale in [1.0, 1.25, 1.5] {
            theme::apply(&ctx, Color32::LIGHT_BLUE, scale);
            for (width, compact) in [(260.0, true), (445.0, true), (580.0, false)] {
                let stage = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, 220.0));
                let input = egui::RawInput { screen_rect: Some(stage), ..Default::default() };
                for (at, text) in [(frame_tick(224, 30), "00:07.4666667"), (end, "Last")] {
                    editor.playhead = at;
                    let mut output = ctx.run_ui(input.clone(), |ui| {
                        region(ui, "time-test", stage, |ui| {
                            if compact {
                                editor.compact_preview_transport(ui, Color32::LIGHT_BLUE);
                            } else {
                                editor.stage_card(ui, Color32::LIGHT_BLUE);
                            }
                        });
                    });
                    output.textures_delta.clear();
                    if compact && width >= 400.0 {
                        for glyph in ["‹│", "│›"] {
                            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                                egui::Shape::Text(t) if t.galley.text() == glyph
                                    && shape.clip_rect.contains_rect(t.visual_bounding_rect()))),
                                "Missing frame control {glyph} at {width} points and {scale} scale");
                        }
                    }
                    let feedback = output.shapes.iter().find_map(|shape| {
                        let egui::epaint::Shape::Text(label) = &shape.shape else { return None };
                        let message = label.galley.text();
                        (message.contains(text) && message.contains("225")).then_some((shape, label))
                    }).expect("Missing frame feedback");
                    assert!(!feedback.1.galley.elided,
                        "Frame feedback {:?} elided at {width} points and {scale} scale", feedback.1.galley.text());
                    assert!(feedback.0.clip_rect.expand(1.0).contains_rect(
                        Rect::from_min_size(feedback.1.pos, feedback.1.galley.size())
                    ), "Frame feedback clipped at {width} points and {scale} scale");
                }
            }
        }
    }

    #[test]
    fn title_dialog_keeps_style_choices_together_and_rejects_blank_text() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx, theme::TEXT, 1.0);
        let mut editor = Workbench::default();
        editor.start_generator(Generated::Title);
        let draft = editor.generator.as_mut().unwrap();
        draft.overlay = Some(Default::default());
        draft.text = "  ".into();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1024.0, 690.0));
        let frame = |editor: &mut Workbench, events| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                |ui| editor.generator_prompt(ui.ctx()));
            out.textures_delta.clear();
            out.shapes
        };
        frame(&mut editor, Vec::new());
        let shapes = frame(&mut editor, Vec::new());
        let center = |label: &str| shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text()==label => Some(text.visual_bounding_rect().center()),
            _ => None,
        }).unwrap_or_else(|| panic!("missing {label}"));
        for (first, last) in [("Top", "Bottom"), ("Small", "Large")] {
            assert!((center(first).y - center(last).y).abs() < 2.0, "{first} and {last} should share a row");
        }
        let target = center("Add to Timeline");
        let click = |pressed| egui::Event::PointerButton {
            pos: target, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(&mut editor, vec![egui::Event::PointerMoved(target), click(true)]);
        frame(&mut editor, vec![click(false)]);
        assert!(editor.generator.is_some(), "a blank title must remain editable");
        assert!(editor.history.project.captions.is_empty());

        editor.generator.as_mut().unwrap().text = "Line of credits\n".repeat(40);
        let compact = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(430.0, 295.0));
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(compact), ..Default::default() },
                |ui| editor.generator_prompt(ui.ctx()));
            out.textures_delta.clear();
        }
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(compact), ..Default::default() },
            |ui| editor.generator_prompt(ui.ctx()));
        out.textures_delta.clear();
        for label in ["Add to Timeline", "Cancel"] {
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == label && compact.intersect(shape.clip_rect).contains_rect(text.visual_bounding_rect()))),
                "{label} must remain visible with a long title on a small display");
        }
    }

    #[test]
    fn escape_from_focus_respects_the_dialog_popup_and_text_input() {
        let ctx = egui::Context::default();
        let mut editor = Workbench { preview_expanded: true, preview_focus: true, ..Default::default() };
        let escape = |pressed| egui::Event::Key {
            key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let tap = || vec![escape(true), escape(false)];
        let paint = |editor: &mut Workbench, events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                editor.exit_preview_focus_on_escape(ui.ctx());
                editor.seek_dialog(ui.ctx(), ui.max_rect());
                editor.preview_text_focused = ui.ctx().text_edit_focused();
            });
            output.textures_delta.clear();
        };

        editor.seek_input = Some((String::new(), true));
        paint(&mut editor, vec![]);
        paint(&mut editor, tap());
        assert!(editor.seek_input.is_none(), "the dialog should handle Escape");
        assert!(editor.preview_focus, "closing the dialog should retain Focus");

        let menu = egui::Id::unique("preview-rate-menu-test");
        egui::Popup::open_id(&ctx, menu);
        paint(&mut editor, tap());
        assert!(editor.preview_focus, "the open menu takes priority");
        egui::Popup::close_id(&ctx, menu);

        let mut text = String::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.text_edit_singleline(&mut text).request_focus();
            editor.preview_text_focused = ui.ctx().text_edit_focused();
        });
        output.textures_delta.clear();
        assert!(editor.preview_text_focused);
        paint(&mut editor, vec![escape(true)]);
        assert!(editor.preview_focus, "releasing text focus should retain Focus");

        paint(&mut editor, vec![escape(true)]);
        assert!(editor.preview_focus, "a repeated Escape should retain Focus");
        paint(&mut editor, vec![escape(false)]);
        paint(&mut editor, tap());
        assert!(!editor.preview_focus);
        assert!(editor.preview_expanded, "Escape returns to Expanded");
    }

    #[test]
    fn preparing_playback_has_a_transport_status_without_covering_the_picture() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx, theme::TEXT, 1.0);
        let mut editor = Workbench::default();
        editor.history.project.color([40; 3], 3 * TICKS_PER_SECOND).unwrap();
        editor.toggle_play(&ctx);
        assert!(editor.preview.preparing(0));
        for (width, expanded) in [(350.0, false), (620.0, true)] {
            editor.preview_expanded = expanded;
            let stage = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 310.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(stage), ..Default::default() }, |ui| {
                region(ui, "preparing-transport", stage, |ui| editor.stage_card(ui, Color32::LIGHT_BLUE));
            });
            output.textures_delta.clear();
            let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => Some(text.galley.text()),
                _ => None,
            }).collect();
            let (previous, next) = if expanded { ("Previous Frame", "Next Frame") } else { ("‹│", "│›") };
            for expected in [if expanded { "Preparing…" } else { "Load…" }, previous, next] { assert!(texts.contains(&expected), "{texts:?}"); }
            assert!(!texts.iter().any(|text| text.starts_with("Loading frame") || text.starts_with("Preparing playback")));
        }
        editor.pause();
        assert!(!editor.preview.preparing(0));
    }

    #[test]
    fn long_project_clock_stays_beside_the_frame_buttons_during_preparation() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let mut editor = Workbench::default();
        editor.history.project.canvas.fps = 25;
        editor.history.project.color([40; 3], ticks(256.76)).unwrap();
        editor.playhead = ticks(241.76);
        for scale in [1.0, 1.25, 1.5] {
            theme::apply(&ctx, theme::TEXT, scale);
            for width in [350.0, 425.0, 620.0] {
                let stage = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 200.0));
                let paint = |editor: &mut Workbench| {
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(stage), ..Default::default() }, |ui| {
                        region(ui, "long-project-clock", stage, |ui| editor.stage_card(ui, theme::TEXT));
                    });
                    output.textures_delta.clear();
                    let find = |labels: &[&str]| {
                        output.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(t) if labels.contains(&t.galley.text()) && !t.galley.elided
                                && shape.clip_rect.expand(1.0).contains_rect(t.visual_bounding_rect()) => Some(t.visual_bounding_rect()),
                            _ => None,
                        }).unwrap_or_else(|| panic!("{labels:?} missing at width {width} and scale {scale}"))
                    };
                    let next = find(&[if width >= 550.0 { "Next Frame" } else { "│›" }]);
                    let (labels, _) = transport_labels(ticks(241.76), ticks(256.76), 6044, 25);
                    let clock = find(&labels.each_ref().map(String::as_str));
                    assert!((next.center().y - clock.center().y).abs() < 3.0, "clock wrapped at {width}/{scale}");
                    (next, clock)
                };
                let idle = paint(&mut editor);
                editor.toggle_play(&ctx);
                assert!(editor.preview.preparing(editor.playhead));
                let preparing = paint(&mut editor);
                assert!((preparing.0.left() - idle.0.left()).abs() < 1.0);
                assert!((preparing.1.left() - idle.1.left()).abs() < 1.0);
                editor.pause();
            }
        }
    }

    #[test]
    fn expanded_caption_monitor_enlarges_the_picture_and_keeps_the_lane_on_screen() {
        let mut editor = Workbench::default();
        let end = 3 * TICKS_PER_SECOND;
        editor.history.project.color([40; 3], end).unwrap();
        editor.history.project.caption("Opening cue".into(), cv_core::editor::Span { start: 0, end }).unwrap();
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let viewport = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(980.0, 675.0));
        let mut ordinary = 0.0;
        for expanded in [false, true] {
            editor.preview_expanded = expanded;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                if expanded {
                    editor.focused_preview(ui, Color32::LIGHT_BLUE, true);
                } else {
                    let stage = Rect::from_min_size(ui.min_rect().min, egui::vec2(500.0, 305.0));
                    region(ui, "regular-caption-monitor", stage, |ui| editor.stage_card(ui, Color32::LIGHT_BLUE));
                }
            });
            output.textures_delta.clear();
            let area = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == Color32::BLACK => Some(r.rect.intersect(shape.clip_rect).area()),
                _ => None,
            }).fold(0.0_f32, f32::max);
            if expanded {
                assert!(area > ordinary * 1.8, "expanded {area}, ordinary {ordinary}");
                for required in ["Caption", "Captions", "Opening cue"] {
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.text() == required && s.clip_rect.contains_rect(t.visual_bounding_rect()))),
                        "missing {required} in expanded review");
                }
            } else {
                assert!(area > 0.0);
                ordinary = area;
            }
        }
    }

    #[test]
    fn expanded_preview_opens_focus_with_a_larger_picture_and_reachable_controls() {
        use cv_core::editor::Span;

        let caption = "Welcome to the matinee.\nBienvenue à la matinée.";
        // The first work surface matches the 125%-scaled 1100 × 700 review window.
        for (window, canvas, caption_timeline, minimum_picture) in [
            ([880.0, 560.0], [1280, 720], true, [520.0, 292.0]),
            ([760.0, 520.0], [1080, 1080], true, [245.0, 245.0]),
            ([520.0, 415.0], [1080, 1920], false, [76.0, 135.0]),
            ([360.0, 430.0], [1280, 720], false, [185.0, 104.0]),
        ] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            theme::apply(&ctx, Color32::LIGHT_BLUE, 1.0);
            let viewport = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(window[0], window[1]));
            let body = Rect::from_min_max(egui::pos2(80.0, 62.0), viewport.max - egui::vec2(18.0, 14.0));
            let mut editor = Workbench {
                preview_expanded: true,
                playhead: 4 * TICKS_PER_SECOND,
                dock_open: true,
                dock: Dock::Inspector,
                wide_preview_height: Some(250.0),
                ..Default::default()
            };
            let project = &mut editor.history.project;
            project.canvas.width = canvas[0];
            project.canvas.height = canvas[1];
            project.canvas.fps = 25;
            let end = 8 * TICKS_PER_SECOND;
            let shot = project.color([24; 3], end).unwrap();
            project.caption(caption.into(), Span { start: 0, end }).unwrap();
            editor.selected = Some(Selection::Shot(shot));

            let paint = |editor: &mut Workbench, events| {
                let input = egui::RawInput { screen_rect: Some(viewport), events, ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    editor.exit_preview_focus_on_escape(ui.ctx());
                    let show_timeline = caption_timeline && !editor.preview_focus;
                    region(ui, "focus-layout-test", body, |ui| editor.focused_preview(ui, Color32::LIGHT_BLUE, show_timeline));
                });
                output.textures_delta.clear();
                output.shapes
            };
            let visible = |shapes: &[egui::epaint::ClippedShape], matches_text: &dyn Fn(&str) -> bool| {
                shapes.iter().find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return None };
                    let rect = text.visual_bounding_rect();
                    (matches_text(text.galley.text()) && !text.galley.elided
                        && shape.clip_rect.expand(0.5).contains_rect(rect)).then_some(rect)
                })
            };
            let picture = |shapes: &[egui::epaint::ClippedShape]| {
                shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.fill == Color32::BLACK => Some(r.rect.intersect(shape.clip_rect)),
                    _ => None,
                }).max_by(|a, b| a.area().total_cmp(&b.area())).expect("painted preview picture")
            };

            let expanded = paint(&mut editor, vec![]);
            let focus = visible(&expanded, &|label| label == "Focus Preview").expect("Focus Preview must be visible in Expanded");
            let pos = focus.center();
            let click = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            paint(&mut editor, vec![egui::Event::PointerMoved(pos), click(true)]);
            paint(&mut editor, vec![click(false)]);
            assert!(editor.preview_focus, "Focus Preview button at {window:?}");

            let focused = paint(&mut editor, vec![egui::Event::PointerGone]);
            let rect = picture(&focused);
            assert!(rect.width() >= minimum_picture[0] && rect.height() >= minimum_picture[1], "{window:?} {canvas:?} {rect:?}");
            assert!(body.expand(0.5).contains_rect(rect));
            if caption_timeline {
                assert!(rect.area() >= picture(&expanded).area() * 2.0, "Focus should make space for the picture at {window:?}");
                assert!(visible(&expanded, &|label| label == "Captions").is_some());
                assert!(visible(&focused, &|label| label == "Captions").is_none());
            }
            let exit = visible(&focused, &|label| label == "Exit Focus").expect("Exit Focus");
            let readout = visible(&focused, &|label| label == caption).expect("both lines of the caption readout");
            let play = visible(&focused, &|label| label == "Play").expect("Play");
            assert!(exit.bottom() < rect.top() && rect.bottom() < readout.top() && readout.bottom() < play.top());
            assert!(ctx.interactive_rects_last_pass().into_iter().any(|item| {
                item.width() >= body.width() - 25.0 && item.top() > readout.center().y
                    && item.bottom() <= play.top() && body.expand(0.5).contains_rect(item)
            }), "the scrub slider must fit between the caption and transport");
            for alternatives in [["Previous Frame", "‹│"], ["Next Frame", "│›"]] {
                let control = visible(&focused, &|label| alternatives.contains(&label)).expect("frame step");
                assert!(body.contains_rect(control) && control.top() > readout.bottom());
            }
            let clock = visible(&focused, &|label| label.contains("00:04.000") && label.contains("101")).expect("frame clock");
            assert!(clock.top() > readout.bottom() && body.contains_rect(clock));

            let escape = |pressed| egui::Event::Key {
                key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE,
            };
            let restored = paint(&mut editor, vec![escape(true), escape(false)]);
            assert!(!editor.preview_focus && editor.preview_expanded);
            assert_eq!(picture(&restored), picture(&expanded), "Escape restores the same expanded layout");
            assert_eq!(editor.playhead, 4 * TICKS_PER_SECOND);
            assert!(editor.dock_open && matches!(editor.dock, Dock::Inspector));
            assert!(matches!(editor.selected, Some(Selection::Shot(id)) if id == shot));
            assert_eq!(editor.wide_preview_height, Some(250.0));
        }
    }

    #[test]
    fn compact_caption_readout_keeps_the_ferry_cue_and_two_lines_without_reflow() {
        use cv_core::editor::Span;
        let s = TICKS_PER_SECOND;
        let ordinary = "Have your ticket ready.";
        let bilingual = "Préparez votre billet.\nHave your ticket ready.";
        let long = "Très longue annonce pour le prochain embarquement · ".repeat(8);

        // The first dimensions are the 125%-scaled Windows 1100×700 viewport and its preview card.
        for (viewport_size, stage_size, open_label) in [
            (egui::vec2(880.0, 560.0), egui::vec2(492.0, 187.0), "Expand Preview"),
            (egui::vec2(760.0, 520.0), egui::vec2(388.0, 181.0), "Expand"),
        ] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            theme::apply(&ctx, Color32::LIGHT_BLUE, 1.0);
            let mut editor = Workbench::default();
            editor.history.project.color([24; 3], 8 * s).unwrap();
            for (text, start, end) in [(ordinary, 1, 3), (bilingual, 3, 5), (long.as_str(), 5, 7)] {
                editor.history.project.caption(text.into(), Span { start: start * s, end: end * s }).unwrap();
            }
            let screen = Rect::from_min_size(egui::Pos2::ZERO, viewport_size);
            let stage = Rect::from_min_size(egui::pos2(80.0, 127.0), stage_size);
            let inspector = Rect::from_min_size(stage.right_top() + egui::vec2(9.0, 0.0), egui::vec2(212.0, stage.height()));
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut previous = None;
            for (at, expected, lines, elided) in [
                (0, "—", 1, false), (frame_tick(89, 30), ordinary, 1, false),
                (3 * s, bilingual, 2, false), (5 * s, long.as_str(), 2, true), (7 * s, "—", 1, false),
            ] {
                editor.playhead = at;
                let mut output = ctx.run_ui(input.clone(), |ui| {
                    region(ui, "short-preview", stage, |ui| editor.stage_card(ui, Color32::LIGHT_BLUE));
                    region(ui, "test-inspector", inspector, |ui| { ui.label("Inspector"); });
                });
                output.textures_delta.clear();
                let visible = |name: &str| {
                    output.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        let bounds = text.visual_bounding_rect();
                        (text.galley.text() == name && shape.clip_rect.contains_rect(bounds))
                            .then_some((bounds, text))
                    }).unwrap_or_else(|| {
                        let glyphs: Vec<_> = output.shapes.iter().filter_map(|shape| {
                            let egui::Shape::Text(t) = &shape.shape else { return None };
                            Some((t.galley.text(), t.visual_bounding_rect(), shape.clip_rect))
                        }).collect();
                        panic!("Missing or clipped {name:?} in {viewport_size:?} at {at}: {glyphs:?}")
                    })
                };
                let (caption, text) = visible(expected);
                assert_eq!(text.galley.rows.len(), lines);
                assert_eq!(text.galley.elided, elided);
                let open = visible(open_label).0;
                assert!(caption.left() >= stage.left() && caption.right() < open.left());
                assert!((caption.center().y - open.center().y).abs() < 10.0);
                let picture = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == Color32::BLACK && stage.contains_rect(rect.rect) => Some(rect.rect),
                    _ => None,
                }).expect("preview picture");
                assert!(picture.height() >= 76.0, "preview picture shrank at {viewport_size:?}");
                let geometry = [picture, visible("Play").0, visible("‹│").0, visible("│›").0, open, visible("Inspector").0];
                if let Some(prior) = previous { assert_eq!(prior, geometry, "cue changed the layout"); }
                previous = Some(geometry);
            }
        }
    }

    #[test]
    fn caption_readout_shows_both_languages_at_the_held_last_frame() {
        use cv_core::editor::Span;
        let ctx = egui::Context::default();
        let mut editor = Workbench::default();
        editor.history.project.canvas.fps = 30;
        let end = 3 * TICKS_PER_SECOND;
        editor.history.project.color([42; 3], end).unwrap();
        editor.history.project.caption("Café\nDeuxième ligne".into(), Span { start: TICKS_PER_SECOND, end }).unwrap();
        let stage = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(585.0, 310.0));
        for at in [0, TICKS_PER_SECOND, end] {
            editor.playhead = at;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(stage), ..Default::default() }, |ui| {
                region(ui, "caption-readout-test", stage, |ui| editor.stage_card(ui, Color32::LIGHT_BLUE));
            });
            output.textures_delta.clear();
            let expected = if at == 0 { "—" } else { "Café  ·  Deuxième ligne" };
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                if t.galley.text() == expected && !t.galley.elided
                    && shape.clip_rect.contains_rect(t.visual_bounding_rect()))), "missing readout at {at}");
        }
    }

    #[test]
    fn relink_reports_the_replacement_after_it_passes_validation() {
        let mut editor = Workbench::default();
        let info = AssetInfo {
            kind: AssetKind::Video, duration: 2 * TICKS_PER_SECOND,
            fps_milli: Some(25_000), width: 640, height: 360,
        };
        let id = editor.history.project.import("old.mp4".into(), info.clone()).unwrap();
        editor.history.project.append(id).unwrap();
        let ctx = egui::Context::default();
        for (name, duration) in [("short.mp4", TICKS_PER_SECOND), ("new.mp4", info.duration)] {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(RelinkReplacement {
                path: name.into(), info: AssetInfo { duration, ..info }, aliases: Vec::new(),
            })).unwrap();
            let original = editor.history.project.asset(id).unwrap().path.clone();
            editor.relink_task = Some(RelinkTask { id, original, result: rx });
            editor.finish_relink(&ctx);
            if duration < info.duration {
                assert!(matches!(editor.notice, Some(Notice::Error(_))));
                assert!(editor.history.project.asset(id).unwrap().path.ends_with("old.mp4"));
            } else {
                assert!(editor.pending_relink.is_some());
                assert!(editor.history.project.asset(id).unwrap().path.ends_with("old.mp4"));
                editor.confirm_relink(&ctx);
                assert!(matches!(&editor.notice, Some(Notice::Info(receipt)) if receipt == "Relinked new.mp4"));
                assert!(editor.history.project.asset(id).unwrap().path.ends_with("new.mp4"));
            }
        }
        editor.undo(&ctx);
        assert!(editor.notice.is_none());
        assert!(editor.history.project.asset(id).unwrap().path.ends_with("old.mp4"));

        let (send, result) = mpsc::channel();
        let original = editor.history.project.asset(id).unwrap().path.clone();
        editor.relink_task = Some(RelinkTask { id, original, result });
        editor.redo(&ctx);
        send.send(Ok(RelinkReplacement { path: "late.mp4".into(), info, aliases: Vec::new() })).unwrap();
        editor.finish_relink(&ctx);
        assert!(editor.notice.is_none());
        assert!(editor.history.project.asset(id).unwrap().path.ends_with("new.mp4"));
    }

    #[test]
    fn duplicate_relink_validates_before_waiting_for_confirmation_and_is_undoable() -> Result<()> {
        let files = tempfile::tempdir()?;
        let reused = files.path().join("wide.mp4");
        let old = files.path().join("missing replay.mp4");
        let side = files.path().join("side");
        std::fs::create_dir(&side)?;
        std::fs::write(&reused, b"fixture")?;
        let alias = side.join("..").join("wide.mp4");
        let info = AssetInfo {
            kind: AssetKind::Video, duration: 4 * TICKS_PER_SECOND,
            fps_milli: Some(25_000), width: 640, height: 360,
        };
        let mut editor = Workbench::default();
        let wide = editor.history.project.import(reused.clone(), info)?;
        let replay = editor.history.project.import(old.clone(), info)?;
        editor.history.project.append(replay)?;
        editor.saved = Some(editor.history.project.clone());
        let ctx = egui::Context::default();
        let queue = |editor: &mut Workbench, path: PathBuf, candidate_info| {
            let (sender, receiver) = mpsc::channel();
            let aliases = relink_aliases(&path, vec![(wide, reused.clone())]);
            sender.send(Ok(RelinkReplacement { path, info: candidate_info, aliases })).unwrap();
            editor.relink_task = Some(RelinkTask { id: replay, original: old.clone(), result: receiver });
            editor.finish_relink(&ctx);
        };

        queue(&mut editor, reused.clone(), AssetInfo { duration: TICKS_PER_SECOND, ..info });
        assert!(matches!(editor.notice, Some(Notice::Error(_))));
        assert!(editor.pending_relink.is_none());
        queue(&mut editor, alias, info);
        assert!(editor.pending_relink.is_some());
        assert!(!editor.dirty());
        assert!(!editor.history.can_undo());
        assert_eq!(editor.history.project.asset(replay).unwrap().path, old);

        editor.pending_relink = None;
        queue(&mut editor, reused.clone(), info);
        editor.confirm_relink(&ctx);
        assert_eq!(editor.history.project.asset(replay).unwrap().path, reused);
        assert!(editor.dirty());
        editor.undo(&ctx);
        assert_eq!(editor.history.project.asset(replay).unwrap().path, old);
        assert!(!editor.dirty());

        queue(&mut editor, reused.clone(), info);
        let newer = files.path().join("newer replay.mp4");
        editor.history.project.relink(replay, newer.clone(), info)?;
        editor.confirm_relink(&ctx);
        assert_eq!(editor.history.project.asset(replay).unwrap().path, newer);
        assert!(editor.pending_relink.is_none());
        Ok(())
    }

    #[test]
    fn matching_media_relinks_directly_but_a_different_duration_requires_review() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("original").join("Replay.mp4");
        let received = dir.path().join("received").join("Replay.mp4");
        let info = AssetInfo { kind: AssetKind::Video, duration: 8 * TICKS_PER_SECOND,
            fps_milli: Some(25_000), width: 640, height: 360 };
        let mut editor = Workbench::default();
        let id = editor.history.project.import(original.clone(), info)?;
        editor.history.project.append(id)?;
        let ctx = egui::Context::default();
        let queue = |editor: &mut Workbench, replacement_info| {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(RelinkReplacement { path: received.clone(), info: replacement_info, aliases: Vec::new() })).unwrap();
            editor.relink_task = Some(RelinkTask { id, original: original.clone(), result: rx });
            editor.finish_relink(&ctx);
        };
        queue(&mut editor, AssetInfo { duration: 12 * TICKS_PER_SECOND, ..info });
        let review = editor.pending_relink.take().expect("different duration");
        assert!(!review.already_used);
        assert_eq!(editor.history.project.asset(id).unwrap().path, original);
        assert!(!editor.history.can_undo());
        queue(&mut editor, info);
        assert!(editor.pending_relink.is_none());
        assert_eq!(editor.history.project.asset(id).unwrap().path, received);
        Ok(())
    }

    #[test]
    fn cancelled_export_shows_retry_and_keeps_a_newly_occupied_destination() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("original export.mp4");
        std::fs::write(&path, b"another export")?;
        let ctx = egui::Context::default();
        let mut editor = Workbench::default();
        editor.history.project.color([40; 3], TICKS_PER_SECOND)?;
        let draw = |editor: &mut Workbench, events| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 110.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                ui.horizontal(|ui| editor.cancelled_export_status(ui, &path));
            });
            output.textures_delta.clear();
            output
        };
        let output = draw(&mut editor, vec![]);
        let labels: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => Some(text),
            _ => None,
        }).collect();
        let retry = labels.iter().find(|text| text.galley.text() == "Retry same name").unwrap();
        let at = retry.visual_bounding_rect().center();
        assert!(labels.iter().any(|text| text.galley.text() == "Export cancelled · original export.mp4"));
        assert!(labels.iter().any(|text| text.galley.text() == "Choose new filename…"));
        assert!(!labels.iter().any(|text| text.galley.text() == "Details"));
        let button = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        draw(&mut editor, vec![egui::Event::PointerMoved(at), button(true)]);
        draw(&mut editor, vec![button(false)]);
        assert!(matches!(&editor.notice, Some(Notice::ExportError(error)) if error.contains("This file already exists")));
        assert_eq!(editor.last_export.as_deref(), Some(path.as_path()));
        assert!(editor.export.idle());
        assert_eq!(std::fs::read(&path)?, b"another export");
        Ok(())
    }

    #[test]
    fn export_dialog_suggests_an_available_version() {
        let occupied = |p: &Path| ["Game.mp4", "Game (2).mp4"].iter().any(|name| p.ends_with(name));
        assert_eq!(suggest_output(Path::new("Game.mp4"), occupied), "Game (3).mp4");
        assert_eq!(suggest_output(Path::new("Game (2).mp4"), occupied), "Game (3).mp4");
        let fresh = Path::new("Fresh.mp4");
        assert_eq!(suggest_output(fresh, occupied), "Fresh.mp4");
        assert_eq!(suggest_output(fresh, |p| p == fresh || occupied(p)), "Fresh (2).mp4");
    }

    #[test]
    fn undo_to_saved_project_clears_unsaved_state() {
        let mut editor = Workbench::default();
        let ctx = egui::Context::default();
        assert!(!editor.dirty());
        editor.change(&ctx, |p| p.color([15, 30, 45], TICKS_PER_SECOND)).unwrap();
        assert!(editor.dirty());
        editor.undo(&ctx);
        assert!(!editor.dirty());
        editor.redo(&ctx);
        assert!(editor.dirty());
    }
}
