//! Exact timeline and canvas values, committed as a single history edit.
use super::{clock, filename, frame_tick, seconds, ticks, Selection, Workbench};
use crate::theme;
use anyhow::{ensure, Context as _, Result};
use cv_core::editor::{Asset, AssetKind, AudioFade, Canvas, Framing, Project, Rotation, SoundRole, Source, Span, VisualTransform};
use eframe::egui::{self, RichText, Ui};

#[derive(Clone, PartialEq)]
enum Properties {
    Shot { source: Source, input: f64, output: f64, gain: f64, fade: [f64; 2], visual_transform: VisualTransform },
    Sound { role: SoundRole, at: f64, input: f64, output: f64, gain: f64, fade: [f64; 2] },
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ShotTab {
    #[default]
    Timing,
    Framing,
    CameraAudio,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SoundTab {
    #[default]
    Mix,
    Timing,
}

const CANVAS_PRESETS: [(&str, (u32, u32)); 5] = [
    ("Landscape · 720p", (1280, 720)),
    ("Landscape · 1080p", (1920, 1080)),
    ("Portrait · 720 × 1280", (720, 1280)),
    ("Portrait · 1080 × 1920", (1080, 1920)),
    ("Square · 1:1", (1080, 1080)),
];

struct CanvasDraft {
    original: Canvas,
    preset: Option<usize>,
    width: String,
    height: String,
    fps: u32,
}

impl CanvasDraft {
    fn new(canvas: Canvas) -> Self {
        let preset = CANVAS_PRESETS.iter().position(|(_, size)| *size == (canvas.width, canvas.height));
        Self {
            original: canvas,
            preset,
            width: canvas.width.to_string(),
            height: canvas.height.to_string(),
            fps: canvas.fps,
        }
    }

    fn sync(&mut self, canvas: Canvas) {
        if (self.original.width, self.original.height) != (canvas.width, canvas.height) {
            *self = Self::new(canvas);
        } else if self.original.fps != canvas.fps {
            self.original.fps = canvas.fps;
            self.fps = canvas.fps;
        }
    }

    fn use_source_size(&mut self, width: u32, height: u32) {
        self.preset = None;
        self.width = width.to_string();
        self.height = height.to_string();
    }

    fn value(&self) -> std::result::Result<Canvas, &'static str> {
        let (width, height) = if let Some(preset) = self.preset {
            CANVAS_PRESETS[preset].1
        } else {
            let whole = |text: &str| text.trim().parse::<u32>()
                .map_err(|_| "Enter whole numbers for width and height.");
            let (width, height) = (whole(&self.width)?, whole(&self.height)?);
            validate_canvas_size(width, height)?;
            (width, height)
        };
        Ok(Canvas { width, height, fps: self.fps })
    }
}

// Use the dimensions accepted by Project::validate. Export checks the encoder
// on the current Windows device without restricting portable project files.
fn validate_canvas_size(width: u32, height: u32) -> std::result::Result<(), &'static str> {
    if !(16..=8192).contains(&width) || !(16..=8192).contains(&height) {
        return Err("Width and height must each be between 16 and 8192 px.");
    }
    if width % 2 != 0 || height % 2 != 0 {
        return Err("Width and height must both be even.");
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Inspector {
    selection: Option<Selection>,
    revision: Option<u64>,
    properties: Option<Properties>,
    original: Option<Properties>,
    validation_error: Option<String>,
    shot_tab: ShotTab,
    sound_tab: SoundTab,
    frame_units: bool,
    name: String,
    canvas: Option<CanvasDraft>,
    scroll_offset: f32,
    owns_wheel_scroll: bool,
}

impl Inspector {
    pub(super) fn audition_draft_gain(&self, id: cv_core::editor::Id, revision: u64) -> Option<f64> {
        if self.selection != Some(Selection::Sound(id)) || self.revision != Some(revision) {
            return None;
        }
        match &self.properties {
            Some(Properties::Sound { gain, .. }) => Some(*gain),
            _ => None,
        }
    }

    pub(super) fn keep_audition_gain(&mut self, id: cv_core::editor::Id, gain: f64, revision: u64) {
        if self.selection != Some(Selection::Sound(id)) { return; }
        if let Some(Properties::Sound { gain: original, .. }) = &mut self.original {
            *original = gain;
        }
        if let Some(Properties::Sound { gain: edited, .. }) = &mut self.properties {
            *edited = gain;
        }
        self.revision = Some(revision);
    }
}

impl Workbench {
    pub(super) fn inspector(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 3.0;
        let mut state = std::mem::take(&mut self.inspector);
        let selection_changed = state.selection != self.selected;
        let revision_changed = state.revision != Some(self.revision);
        if revision_changed {
            state.revision = Some(self.revision);
            state.name = self.history.project.name.clone();
            let canvas = self.history.project.canvas;
            state.canvas.get_or_insert_with(|| CanvasDraft::new(canvas)).sync(canvas);
        }
        if selection_changed {
            state.shot_tab = ShotTab::Timing;
            state.sound_tab = SoundTab::Mix;
            state.scroll_offset = 0.0;
        }
        if selection_changed || revision_changed {
            state.selection = self.selected;
            state.properties = self.selected.and_then(|selection| properties(&self.history.project, selection));
            state.original = state.properties.clone();
            state.validation_error = None;
        }

        if state.properties == state.original { state.validation_error = None; }
        let wheel = inspector_wheel(ui, &mut state.owns_wheel_scroll);
        let sound_selected = matches!(state.properties, Some(Properties::Sound { .. }));
        let compact_sound = sound_selected && (ui.available_width() < 235.0 || ui.available_height() < 200.0);
        let compact_project = self.selected.is_none() && (ui.available_width() < 235.0 || ui.available_height() < 200.0);
        let compact_shot = matches!(state.properties, Some(Properties::Shot { .. }))
            && matches!(state.shot_tab, ShotTab::Timing | ShotTab::Framing) && ui.available_height() < 200.0;
        let asset_shot = matches!(state.properties, Some(Properties::Shot { source: Source::Asset(_), .. }));
        let asset_timing = asset_shot && state.shot_tab == ShotTab::Timing;
        let pane_height = ui.available_height();
        let tight_timing = asset_timing && pane_height < 160.0;
        let compact_header = compact_sound || compact_project || compact_shot;
        if compact_header {
            ui.spacing_mut().interact_size.y = if tight_timing { 22.0 } else { 24.0 };
            ui.spacing_mut().button_padding.y = 3.0;
        }
        if tight_timing {
            ui.spacing_mut().item_spacing.y = 2.0;
        }
        let framing_pending = matches!((&state.properties, &state.original),
            (Some(Properties::Shot { visual_transform: draft, .. }),
             Some(Properties::Shot { visual_transform: saved, .. })) if draft != saved);
        let apply = ui.horizontal_wrapped(|ui| {
            if compact_header || asset_timing {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.spacing_mut().button_padding.x = 5.0;
            }
            // Keep the edit actions on one row when the pane has little horizontal space.
            if !asset_timing || (!tight_timing && ui.available_width() >= 260.0) {
                ui.strong("Inspector");
            }
            let label = if self.selected.is_some() { "Apply Changes" } else { "Apply Project Settings" };
            let pending = if self.selected.is_some() { state.properties != state.original } else {
                state.name != self.history.project.name
                    || state.canvas.as_ref().and_then(|canvas| canvas.value().ok()) != Some(self.history.project.canvas)
            };
            let can_apply = self.selected.is_some() || state.canvas.as_ref().is_some_and(|canvas| canvas.value().is_ok());
            let text = if compact_header { RichText::new(label).small() } else { RichText::new(label) };
            let button = if framing_pending {
                egui::Button::new(text.color(theme::BG)).fill(theme::TEXT)
            } else if pending {
                egui::Button::new(text).stroke(egui::Stroke::new(1.0, theme::TEXT))
            } else {
                egui::Button::new(text)
            };
            let response = ui.add_enabled(can_apply, button)
                .on_disabled_hover_text("Correct the canvas dimensions to apply project settings.")
                .on_hover_text(if pending {
                "Unapplied edits. Enter also applies changes to a selected item."
            } else {
                "Apply edited fields. Enter also applies changes to a selected item."
            });
            if asset_timing {
                trim_units(ui, &mut state.frame_units, self.history.project.canvas.fps);
            }
            if framing_pending && ui.available_rect_before_wrap().width() >= 86.0 {
                ui.label(theme::small("Unapplied"));
            }
            response.clicked()
        }).inner;
        if let Some(Properties::Shot { source: Source::Asset(id), .. }) = &state.properties {
            let video = self.history.project.asset(*id).is_some_and(|asset| asset.info.kind == AssetKind::Video);
            let previous = state.shot_tab;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.spacing_mut().button_padding.x = 5.0;
                let compact = ui.available_width() < 235.0;
                let tab_label = |label| if compact { RichText::new(label).small() } else { RichText::new(label) };
                ui.selectable_value(&mut state.shot_tab, ShotTab::Timing, tab_label("Timing"));
                ui.selectable_value(&mut state.shot_tab, ShotTab::Framing, tab_label("Framing"))
                    .on_hover_text("Picture fit, crop focus, rotation and mirroring");
                if video {
                    ui.selectable_value(&mut state.shot_tab, ShotTab::CameraAudio, tab_label("Camera audio"));
                    if !compact && state.shot_tab == ShotTab::Timing && ui.available_rect_before_wrap().width() > 86.0 { click_to_type_hint(ui); }
                }
            });
            if state.shot_tab != previous {
                state.scroll_offset = 0.0;
            }
        }
        if sound_selected {
            let previous = state.sound_tab;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.spacing_mut().button_padding.x = 5.0;
                ui.selectable_value(&mut state.sound_tab, SoundTab::Mix, "Mix")
                    .on_hover_text("Lane, placement, gain and fades");
                ui.selectable_value(&mut state.sound_tab, SoundTab::Timing, "Timing")
                    .on_hover_text("Source In, Source Out and exact playhead trims");
                if let (SoundTab::Mix, Some(Selection::Sound(id)),
                    Some(Properties::Sound { role: SoundRole::Music, .. }),
                    Some(Properties::Sound { gain, .. })) =
                    (state.sound_tab, self.selected, &state.original, &state.properties)
                {
                    let font = egui::TextStyle::Small.resolve(ui.style());
                    let available = ui.available_rect_before_wrap().width() - 2.0 * ui.spacing().button_padding.x;
                    let label = ui.fonts_mut(|fonts| ["Compare Gain…", "Compare…"].into_iter().find(|label| {
                        fonts.layout_no_wrap((*label).to_owned(), font.clone(), theme::TEXT).size().x + 1.0 <= available
                    })).unwrap_or("A/B");
                    let compare = ui.small_button(label);
                    compare.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Compare Gain…"));
                    if compare
                        .on_hover_text("Loop a short passage to compare two music gains").clicked()
                    {
                        if let Err(error) = self.begin_music_audition(id, Some(*gain)) {
                            state.validation_error = Some(format!("{error:#}"));
                        }
                    }
                }
                if state.sound_tab == SoundTab::Timing && ui.available_rect_before_wrap().width() > 86.0 { click_to_type_hint(ui); }
            });
            if state.sound_tab != previous {
                state.scroll_offset = 0.0;
            }
        }
        let asset_timing = asset_shot && state.shot_tab == ShotTab::Timing;
        // Very short panes need one scroll area for the entire Timing tab.
        let pin_asset_timing = asset_timing && pane_height >= 120.0;
        if pin_asset_timing {
            if let (Some(selection), Some(Properties::Shot { source: Source::Asset(id), input, output, .. })) =
                (self.selected, &mut state.properties)
            {
                let project = &self.history.project;
                let asset = project.asset(*id).unwrap();
                let unit = state.frame_units.then_some(project.canvas.fps);
                asset_timing_fields(ui, asset, input, output, unit);
                self.shot_playhead_controls(ui, selection);
            }
        }
        if pin_asset_timing || !asset_timing {
            validation_message(ui, state.validation_error.as_deref());
        }
        // Keep the thumb visible when there are more Inspector fields below the fold.
        ui.spacing_mut().scroll.floating = false;
        let kinetic = &mut ui.spacing_mut().scroll.kinetic;
        kinetic.decay_time = 0.0;
        kinetic.rubber_band = false;
        let scroll = egui::ScrollArea::vertical()
            .id_salt("editor-inspector-fields")
            .max_height(ui.available_height())
            .min_scrolled_height(0.0)
            .vertical_scroll_offset(state.scroll_offset)
            .scroll_source(egui::scroll_area::ScrollSource {
                mouse_wheel: false,
                ..Default::default()
            })
            .animated(false)
            .show(ui, |ui| {
                if wheel != 0.0 {
                    ui.scroll_with_delta(egui::vec2(0.0, wheel));
                }
                if let Some(selection) = self.selected {
                    self.item_properties(ui, &mut state, selection, pin_asset_timing);
                    ui.separator();
                    egui::CollapsingHeader::new("Project Settings").show(ui, |ui| {
                        self.project_properties(ui, &mut state, true);
                    });
                } else {
                    self.project_properties(ui, &mut state, false);
                }
            });
        state.scroll_offset = scroll.state.clamped_offset().y;
        let enter = self.selected.is_some() && state.properties != state.original && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if self.music_audition.is_none() && (apply || enter) {
            self.notice = None;
            if let (Some(selection), Some(values)) = (self.selected, state.properties.as_ref()) {
                if state.original.as_ref() != Some(values) {
                    state.validation_error = self.apply_item(ui.ctx(), selection, values.clone())
                        .err().map(|error| format!("{error:#}"));
                    ui.ctx().request_repaint();
                }
            } else if self.selected.is_none() {
                self.apply_project_settings(ui.ctx(), &state);
            }
        }
        self.inspector = state;
    }

    fn canvas_source(&self) -> Option<&Asset> {
        let project = &self.history.project;
        let picture = |id| project.asset(id).filter(|asset| asset.info.kind != AssetKind::Audio);
        let shot_source = |shot: &cv_core::editor::Shot| match shot.source {
            Source::Asset(id) => picture(id),
            _ => None,
        };
        let selected_shot = match self.selected {
            Some(Selection::Shot(id)) => project.shots.iter().find(|shot| shot.id == id).and_then(shot_source),
            _ => None,
        };
        self.selected_asset.and_then(picture)
            .or(selected_shot)
            .or_else(|| project.shots.iter().find_map(shot_source))
    }

    fn project_properties(&mut self, ui: &mut Ui, state: &mut Inspector, show_apply: bool) {
        let Some(canvas) = &mut state.canvas else { return; };
        let source = self.canvas_source();
        let size_label = canvas.preset.map_or("Custom", |index| CANVAS_PRESETS[index].0);
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Canvas");
            egui::ComboBox::from_id_salt("editor-canvas")
                .width(148.0)
                .height(255.0)
                .selected_text(size_label)
                .show_ui(ui, |ui| {
                    ui.spacing_mut().interact_size.y = 26.0;
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.selectable_value(&mut canvas.preset, None, "Custom");
                    let supported = source.is_some_and(|asset| validate_canvas_size(asset.info.width, asset.info.height).is_ok());
                    let matched = ui.add_enabled(supported, egui::Button::new("Match Source Size"));
                    if let Some(asset) = source {
                        let (width, height) = (asset.info.width, asset.info.height);
                        if matched.on_hover_text(format!("{} · {width} × {height} px", filename(&asset.path)))
                            .on_disabled_hover_text("The source dimensions must be even and between 16 and 8192 px.")
                            .clicked()
                        {
                            canvas.use_source_size(width, height);
                            ui.close();
                        }
                    } else {
                        matched.on_disabled_hover_text("Select a video or still in the Media Bin or add a picture to the timeline.");
                    }
                    ui.separator();
                    for (index, (name, _)) in CANVAS_PRESETS.iter().enumerate() {
                        ui.selectable_value(&mut canvas.preset, Some(index), *name);
                    }
                })
                .response
                .labelled_by(label.id);
        });
        if canvas.preset.is_none() {
            ui.columns_const(|[width, height]| {
                let dimension = |column: &mut Ui, label, value: &mut String| {
                    let label = column.label(label);
                    column.add(egui::TextEdit::singleline(value).desired_width(column.available_width().min(112.0)))
                        .labelled_by(label.id);
                };
                dimension(width, "Width (px)", &mut canvas.width);
                dimension(height, "Height (px)", &mut canvas.height);
            });
            if let Err(error) = canvas.value() {
                ui.add(egui::Label::new(RichText::new(error).color(theme::DANGER)).wrap());
            }
        }
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Frame Rate");
            egui::ComboBox::from_id_salt("editor-fps")
                .width(88.0)
                .selected_text(format!("{} fps", canvas.fps))
                .show_ui(ui, |ui| {
                    for fps in [24, 25, 30, 60] { ui.selectable_value(&mut canvas.fps, fps, format!("{fps} fps")); }
                })
                .response
                .labelled_by(label.id);
        });
        ui.label("Project Name");
        ui.add(egui::TextEdit::singleline(&mut state.name).desired_width(ui.available_width()));
        if show_apply && ui.add_enabled(canvas.value().is_ok(), egui::Button::new("Apply Project Settings")).clicked() {
            self.apply_project_settings(ui.ctx(), state);
        }
    }

    fn apply_project_settings(&mut self, ctx: &egui::Context, state: &Inspector) {
        let Some(canvas) = state.canvas.as_ref().and_then(|draft| draft.value().ok()) else { return; };
        let name = state.name.trim().to_owned();
        if self.history.project.name == name && self.history.project.canvas == canvas { return; }
        self.change(ctx, |project| {
            ensure!(!name.is_empty(), "Enter a project name.");
            project.name = name;
            project.canvas = canvas;
            Ok(())
        });
    }

    fn item_properties(&mut self, ui: &mut Ui, state: &mut Inspector, selection: Selection, pinned_timing: bool) {
        let Some(values) = &mut state.properties else { return; };
        let project = &self.history.project;
        let at = match selection {
            Selection::Shot(id) => project.shot_start(id).unwrap_or(0),
            Selection::Sound(id) => project.sounds.iter().find(|sound| sound.id == id).map_or(0, |sound| sound.at),
        };
        match values {
            Properties::Shot { source, input, output, gain, fade, visual_transform } => {
                let fps = project.canvas.fps;
                let still_limit = seconds(i64::MAX as u64);
                match source {
                    Source::Asset(id) => {
                        let asset = project.asset(*id).unwrap();
                        match state.shot_tab {
                            ShotTab::Timing => {
                                if !pinned_timing {
                                    asset_timing_fields(ui, asset, input, output, state.frame_units.then_some(fps));
                                }
                            }
                            ShotTab::Framing => {
                                visual_transform_fields(ui, visual_transform);
                                asset_name(ui, asset);
                            }
                            ShotTab::CameraAudio => {
                                gain_field(ui, gain);
                                fade_fields(ui, fade, *output - *input);
                                asset_name(ui, asset);
                            }
                        }
                    }
                    Source::Title(title) => {
                        ui.horizontal_wrapped(|ui| {
                            trim_units(ui, &mut state.frame_units, fps);
                            ui.label("Title Text");
                        });
                        ui.add(egui::TextEdit::singleline(title).desired_width(ui.available_width()));
                        duration_field(ui, *input, output, still_limit, state.frame_units.then_some(fps));
                    }
                    Source::Color(color) => {
                        ui.horizontal_wrapped(|ui| {
                            trim_units(ui, &mut state.frame_units, fps);
                            ui.label("Matte Color");
                            ui.color_edit_button_srgb(color);
                        });
                        duration_field(ui, *input, output, still_limit, state.frame_units.then_some(fps));
                    }
                }
                let timing = state.shot_tab == ShotTab::Timing;
                if timing {
                    if !pinned_timing {
                        self.shot_playhead_controls(ui, selection);
                    }
                    if let Source::Asset(id) = source {
                        if !pinned_timing {
                            validation_message(ui, state.validation_error.as_deref());
                        }
                        asset_name(ui, self.history.project.asset(*id).unwrap());
                    }
                }
                if let Some(index) = self.selected_shot_index() {
                    ui.label(RichText::new(format!("Video {} · Timeline start {}", index + 1, clock(at))).small().color(theme::TEXT_DIM));
                }
                if timing { return; }
            }
            Properties::Sound { role, at, input, output, gain, fade } => {
                let Selection::Sound(id) = selection else { return; };
                let sound = project.sounds.iter().find(|sound| sound.id == id).unwrap();
                let asset = project.asset(sound.asset).unwrap();
                match state.sound_tab {
                    SoundTab::Mix => {
                        time_field(ui, "Start on Timeline", at, seconds(i64::MAX as u64));
                        gain_field(ui, gain);
                        let duration = *output - *input;
                        if ui.available_width() < 235.0 {
                            let [fade_in, fade_out] = fade;
                            let in_limit = duration.max(*fade_in);
                            let out_limit = duration.max(*fade_out);
                            paired_time_fields(ui, [("Fade in", fade_in, in_limit), ("Fade out", fade_out, out_limit)], None);
                        } else {
                            fade_fields(ui, fade, duration);
                        }
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("editor-sound-role").width(83.0)
                                .selected_text(format!("{} lane", super::role_name(*role)))
                                .show_ui(ui, |ui| {
                                    for lane in [SoundRole::Voice, SoundRole::Music, SoundRole::Effect] {
                                        ui.selectable_value(role, lane, super::role_name(lane));
                                    }
                                }).response.on_hover_text("Choose the audio lane for this occurrence");
                            ui.add(egui::Label::new(filename(&asset.path)).truncate())
                                .on_hover_text(asset.path.display().to_string());
                        });
                        return;
                    }
                    SoundTab::Timing => {
                        trim_fields(ui, input, output, seconds(asset.info.duration), None);
                    }
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Set In at Playhead").clicked() { self.mark_trim(selection, true, ui.ctx()); }
            if ui.button("Set Out at Playhead").clicked() { self.mark_trim(selection, false, ui.ctx()); }
        });
    }

    fn shot_playhead_controls(&mut self, ui: &mut Ui, selection: Selection) {
        ui.horizontal_wrapped(|ui| {
            shot_timing_spacing(ui);
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.spacing_mut().button_padding.x = 5.0;
            ui.label("At playhead");
            let set_in = ui.button("Set In").on_hover_text("Set In at Playhead");
            let set_out = ui.button("Set Out").on_hover_text("Set Out at Playhead");
            if set_in.clicked() { self.mark_trim(selection, true, ui.ctx()); }
            if set_out.clicked() { self.mark_trim(selection, false, ui.ctx()); }
        });
    }

    fn apply_item(&mut self, ctx: &egui::Context, selection: Selection, values: Properties) -> Result<()> {
        self.history.edit(|project| {
            match (selection, values) {
                (Selection::Shot(id), Properties::Shot { source, input, output, gain, fade, visual_transform }) => {
                    let shot = project.shots.iter_mut().find(|shot| shot.id == id).context("Select a video item")?;
                    shot.source = source;
                    trim_and_fade(&mut shot.range, &mut shot.audio_fade, Span { start: ticks(input), end: ticks(output) }, Some(fade.map(ticks)))?;
                    shot.gain = gain;
                    shot.visual_transform = visual_transform;
                }
                (Selection::Sound(id), Properties::Sound { role, at, input, output, gain, fade }) => {
                    let sound = project.sounds.iter_mut().find(|sound| sound.id == id).context("Select an audio item")?;
                    sound.role = role;
                    sound.at = ticks(at);
                    trim_and_fade(&mut sound.range, &mut sound.audio_fade, Span { start: ticks(input), end: ticks(output) }, Some(fade.map(ticks)))?;
                    sound.gain = gain;
                }
                _ => unreachable!(),
            }
            Ok(())
        })?;
        self.changed(ctx);
        Ok(())
    }

    fn mark_trim(&mut self, selection: Selection, start: bool, ctx: &egui::Context) {
        let playhead = self.playhead;
        self.change(ctx, |project| {
            let min_length = frame_tick(1, project.canvas.fps);
            let (at, range, fade, sound_at) = match selection {
                Selection::Shot(id) => {
                    let at = project.shot_start(id).context("Select a video item")?;
                    let shot = project.shots.iter_mut().find(|shot| shot.id == id).unwrap();
                    (at, &mut shot.range, &mut shot.audio_fade, None)
                }
                Selection::Sound(id) => {
                    let sound = project.sounds.iter_mut().find(|sound| sound.id == id).context("Select an audio item")?;
                    (sound.at, &mut sound.range, &mut sound.audio_fade, Some(&mut sound.at))
                }
            };
            let offset = playhead.checked_sub(at).context("Place the playhead inside the selected item.")?;
            ensure!(offset <= range.len(), "Place the playhead inside the selected item.");
            let mut next = *range;
            if start {
                ensure!(range.len().saturating_sub(offset) >= min_length, "Leave at least one frame in the item.");
                next.start += offset;
                if let Some(value) = sound_at { *value = playhead; }
            } else {
                ensure!(offset >= min_length, "Leave at least one frame in the item.");
                next.end = range.start + offset;
            }
            trim_and_fade(range, fade, next, None)
        });
    }
}

fn inspector_wheel(ui: &Ui, owns_scroll: &mut bool) -> f32 {
    let hovered = ui.is_enabled() && ui.rect_contains_pointer(ui.clip_rect());
    let options = ui.ctx().options(|options| options.input_options);
    let page_height = ui.available_height();
    ui.input_mut(|input| {
        let mut delta_y = 0.0;
        for event in &input.events {
            let egui::Event::MouseWheel { delta, unit, modifiers, phase: egui::TouchPhase::Move, source } = event else {
                continue;
            };
            if *source == egui::MouseWheelSource::Momentum || *delta == egui::Vec2::ZERO {
                continue;
            }
            *owns_scroll = hovered;
            if !hovered || modifiers.matches_any(options.zoom_modifier) {
                continue;
            }
            let horizontal = modifiers.matches_any(options.horizontal_scroll_modifier);
            let vertical = modifiers.matches_any(options.vertical_scroll_modifier);
            let points = match unit {
                egui::MouseWheelUnit::Point => 1.0,
                egui::MouseWheelUnit::Line => options.line_scroll_speed,
                egui::MouseWheelUnit::Page => page_height,
            };
            if horizontal == vertical {
                delta_y += delta.y * points;
            } else if vertical {
                delta_y += (delta.x + delta.y) * points;
            }
        }
        // Keep the global wheel smoothing tail out of the enclosing workspace,
        // even if the pointer leaves the Inspector before the tail is done.
        if hovered || *owns_scroll {
            input.smooth_scroll_delta.y = 0.0;
        }
        if input.pointer.any_down() { 0.0 } else { delta_y }
    })
}

fn properties(project: &Project, selection: Selection) -> Option<Properties> {
    match selection {
        Selection::Shot(id) => project.shots.iter().find(|shot| shot.id == id).map(|shot| Properties::Shot {
            source: shot.source.clone(), input: seconds(shot.range.start), output: seconds(shot.range.end), gain: shot.gain,
            visual_transform: shot.visual_transform,
            fade: fade_ticks(shot.audio_fade).map(seconds),
        }),
        Selection::Sound(id) => project.sounds.iter().find(|sound| sound.id == id).map(|sound| Properties::Sound {
            role: sound.role, at: seconds(sound.at), input: seconds(sound.range.start), output: seconds(sound.range.end), gain: sound.gain,
            fade: fade_ticks(sound.audio_fade).map(seconds),
        }),
    }
}

pub(super) fn time_field(ui: &mut Ui, label: &str, value: &mut f64, limit: f64) -> egui::Response {
    unit_time_field(ui, label, value, limit, None)
}

fn unit_time_field(ui: &mut Ui, label: &str, value: &mut f64, limit: f64, fps: Option<u32>) -> egui::Response {
    ui.horizontal_wrapped(|ui| {
        let text = ui.label(label);
        let field = time_value(ui, value, limit, fps).labelled_by(text.id);
        if label == "Duration" { click_to_type_hint(ui); }
        field
    }).inner
}

fn trim_units(ui: &mut Ui, frame_units: &mut bool, fps: u32) {
    egui::ComboBox::from_id_salt("editor-trim-units").width(78.0)
        .selected_text(if *frame_units { "Frames" } else { "Seconds" })
        .show_ui(ui, |ui| {
            ui.selectable_value(frame_units, false, "Seconds");
            ui.selectable_value(frame_units, true, "Frames");
        }).response.on_hover_text(format!(
        "Enter source trims or card duration in frames on the {fps} fps project clock. Source Out is the first excluded frame."));
}

fn asset_name(ui: &mut Ui, asset: &Asset) {
    ui.add(egui::Label::new(filename(&asset.path)).truncate())
        .on_hover_text(asset.path.display().to_string());
}

fn duration_field(ui: &mut Ui, input: f64, output: &mut f64, limit: f64, fps: Option<u32>) {
    let mut duration = *output - input;
    if unit_time_field(ui, "Duration", &mut duration, limit - input, fps).changed() {
        *output = input + duration;
    }
}

fn validation_message(ui: &mut Ui, error: Option<&str>) {
    if let Some(error) = error {
        ui.add(egui::Label::new(RichText::new(error).color(theme::DANGER)).wrap().selectable(true));
    }
}

fn asset_timing_fields(ui: &mut Ui, asset: &Asset, input: &mut f64, output: &mut f64, fps: Option<u32>) {
    ui.scope(|ui| {
        shot_timing_spacing(ui);
        if asset.info.kind == AssetKind::Video {
            trim_fields(ui, input, output, seconds(asset.info.duration), fps);
        } else {
            duration_field(ui, *input, output, seconds(i64::MAX as u64), fps);
        }
    });
}

fn shot_timing_spacing(ui: &mut Ui) {
    if ui.clip_rect().height() < 125.0 || ui.available_height() < 125.0 {
        ui.spacing_mut().interact_size.y = 22.0;
        ui.spacing_mut().button_padding.y = 3.0;
    }
}

fn trim_fields(ui: &mut Ui, input: &mut f64, output: &mut f64, limit: f64, fps: Option<u32>) {
    paired_time_fields(ui, [("Source In", input, limit), ("Source Out", output, limit)], fps);
}

fn paired_time_fields(ui: &mut Ui, fields: [(&str, &mut f64, f64); 2], fps: Option<u32>) {
    let inline = ui.available_width() >= 310.0;
    ui.columns(2, |columns| {
        for (column, (label, value, limit)) in columns.iter_mut().zip(fields) {
            let field = |ui: &mut Ui| {
                let name = ui.label(label);
                let field = time_value(ui, value, limit, fps).labelled_by(name.id);
                if label == "Source Out" { field.on_hover_text("Exclusive end. Playback stops before this source position."); }
            };
            if inline { column.horizontal(field); } else { column.vertical(field); }
        }
    });
}

fn click_to_type_hint(ui: &mut Ui) {
    let hint = RichText::new("Click to type").small().weak();
    let width = egui::WidgetText::from(hint.clone()).into_galley(ui, Some(egui::TextWrapMode::Extend),
        f32::INFINITY, egui::TextStyle::Small).size().x;
    if ui.available_rect_before_wrap().width() >= width + ui.spacing().item_spacing.x {
        ui.add(egui::Label::new(hint).extend());
    }
}

fn number_field(ui: &mut Ui, control: egui::DragValue<'_>) -> egui::Response {
    ui.scope(|ui| {
        let field = &mut ui.visuals_mut().widgets.inactive;
        field.weak_bg_fill = theme::SIDEBAR;
        field.bg_stroke = egui::Stroke::new(1.0, theme::BORDER_STRONG);
        ui.add(control)
    }).inner.on_hover_cursor(egui::CursorIcon::Text)
}

fn time_value(ui: &mut Ui, value: &mut f64, limit: f64, fps: Option<u32>) -> egui::Response {
    if let Some(fps) = fps {
        let rate = f64::from(fps.max(1));
        let mut frame = *value * rate;
        let response = number_field(ui, egui::DragValue::new(&mut frame).range(0.0..=limit * rate).speed(1.0)
            .max_decimals(4).suffix(" fr").update_while_editing(false));
        if response.changed() { *value = frame / rate; }
        return response.on_hover_text(format!("Frames from the start at {fps} fps. Click to type an exact frame."));
    }
    number_field(ui, egui::DragValue::new(value).range(0.0..=limit).speed(0.02).max_decimals(7)
        .suffix(" s").custom_parser(super::parse_time).update_while_editing(false))
        .on_hover_text("Click to type seconds or minutes:seconds. Ctrl+A replaces the value. Drag to adjust.")
}

fn fade_ticks(fade: Option<AudioFade>) -> [u64; 2] {
    fade.map_or([0, 0], |fade| [fade.fade_in, fade.fade_out])
}

pub(super) fn trim_and_fade(range: &mut Span, fade: &mut Option<AudioFade>, next: Span, durations: Option<[u64; 2]>) -> Result<()> {
    let old = fade_ticks(*fade);
    let new = durations.unwrap_or(old);
    if *range != next || old != new {
        // A split keeps the original fade curve; editing a trim or duration creates a new curve.
        *fade = AudioFade::for_range(next, new[0], new[1])?;
        *range = next;
    }
    Ok(())
}

fn fade_fields(ui: &mut Ui, values: &mut [f64; 2], duration: f64) {
    for (label, value) in ["Fade in", "Fade out"].into_iter().zip(values) {
        let limit = duration.max(*value);
        time_field(ui, label, value, limit);
    }
}

fn visual_transform_fields(ui: &mut Ui, transform: &mut VisualTransform) {
    framing_fields(ui, transform);
    let rotations = [
        (Rotation::None, "0°"),
        (Rotation::Clockwise90, "90°"),
        (Rotation::Clockwise180, "180°"),
        (Rotation::Clockwise270, "270°"),
    ];
    let selected = match transform.rotation {
        Rotation::None => "0°",
        Rotation::Clockwise90 => "90°",
        Rotation::Clockwise180 => "180°",
        Rotation::Clockwise270 => "270°",
    };
    ui.horizontal_wrapped(|ui| {
        let label = ui.label("Rotation");
        egui::ComboBox::from_id_salt("editor-shot-rotation")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for (rotation, text) in rotations {
                    ui.selectable_value(&mut transform.rotation, rotation, text);
                }
            })
            .response
            .labelled_by(label.id)
            .on_hover_text("Clockwise rotation");
    });
    ui.checkbox(&mut transform.mirror, "Mirror Horizontally")
        .on_hover_text("Flip left to right after rotation");

}

fn framing_fields(ui: &mut Ui, transform: &mut VisualTransform) {
    ui.horizontal_wrapped(|ui| {
        let label = ui.label("Mode");
        let mut fill = matches!(transform.framing, Framing::Fill { .. });
        let was_fill = fill;
        ui.selectable_value(&mut fill, false, "Fit").labelled_by(label.id)
            .on_hover_text("Show the whole picture");
        ui.selectable_value(&mut fill, true, "Fill").labelled_by(label.id)
            .on_hover_text("Crop to fill the canvas");
        if fill != was_fill {
            transform.framing = if fill {
                Framing::Fill { horizontal: 50, vertical: 50 }
            } else {
                Framing::Fit
            };
        }
    });
    if let Framing::Fill { horizontal, vertical } = &mut transform.framing {
        let axes = [
            ("Horizontal Focus", horizontal, "0% left · 50% center · 100% right"),
            ("Vertical Focus", vertical, "0% top · 50% center · 100% bottom"),
        ];
        if ui.available_width() >= 360.0 {
            ui.columns(2, |columns| {
                for (column, (label, value, hint)) in columns.iter_mut().zip(axes) {
                    focus_control(column, label, value, hint, false);
                }
            });
        } else {
            let inline = ui.available_width() >= 174.0;
            for (label, value, hint) in axes {
                focus_control(ui, label, value, hint, inline);
            }
        }
    }
}

fn focus_control(ui: &mut Ui, label: &str, value: &mut u8, hint: &str, inline: bool) {
    let compact = ui.available_width() < 220.0;
    let field = |ui: &mut Ui| {
        let axis = ui.label(if compact { RichText::new(label).small() } else { RichText::new(label) });
        if compact {
            ui.spacing_mut().interact_size.y = 26.0;
            ui.spacing_mut().button_padding.y = 4.0;
        }
        ui.spacing_mut().slider_width = (ui.available_width() - 62.0).clamp(26.0, 180.0);
        ui.add(egui::Slider::new(value, 0..=100).suffix("%")).labelled_by(axis.id).on_hover_text(hint);
    };
    if inline { ui.horizontal(field); } else { ui.scope(field); }
}

fn gain_field(ui: &mut Ui, value: &mut f64) {
    ui.horizontal_wrapped(|ui| {
        let text = ui.label("Gain");
        let mut percent = *value * 100.0;
        let field = number_field(ui, egui::DragValue::new(&mut percent).range(0.0..=200.0).speed(1.0)
            .max_decimals(1).suffix("%").update_while_editing(false)).labelled_by(text.id)
            .on_hover_text("Click the number to type a percentage. Ctrl+A selects the value. Drag sideways to adjust.");
        if field.changed() { *value = percent / 100.0; }
        click_to_type_hint(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::editor_layout::region;
    use cv_core::editor::{AssetInfo, TICKS_PER_SECOND};
    use egui::{pos2, vec2, Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Rect, Sense, TouchPhase};
    use std::path::PathBuf;

    struct View {
        preview_y: f32,
        offset: f32,
        focus_y: Option<f32>,
        visible_text: Vec<(String, Rect)>,
    }

    impl View {
        fn shows(&self, label: &str) -> bool {
            self.label_rect(label).is_some()
        }

        fn label_rect(&self, label: &str) -> Option<Rect> {
            self.visible_text.iter().find_map(|(text, rect)| (text == label).then_some(*rect))
        }
    }

    struct Fixture {
        ctx: egui::Context,
        editor: Workbench,
        second: Selection,
        still: Selection,
        height: f32,
        width: f32,
        native_scale: f32,
    }

    impl Fixture {
        fn new() -> Self {
            let mut editor = Workbench::default();
            let project = &mut editor.history.project;
            project.canvas.width = 720;
            project.canvas.height = 1280;
            let video = AssetInfo {
                kind: AssetKind::Video,
                fps_milli: Some(30_000),
                duration: TICKS_PER_SECOND,
                width: 1280,
                height: 720,
            };
            let first = project.import(PathBuf::from("Synthetic wide.mp4"), video).unwrap();
            let second = project.import(PathBuf::from("Synthetic close.mp4"), video).unwrap();
            editor.selected = Some(Selection::Shot(project.append(first).unwrap()));
            let second = Selection::Shot(project.append(second).unwrap());
            let still = project.import(PathBuf::from("Synthetic portrait.png"), AssetInfo {
                kind: AssetKind::Image, fps_milli: None, duration: 0, width: 720, height: 1280,
            }).unwrap();
            let still = Selection::Shot(project.append(still).unwrap());
            for shot in &mut project.shots {
                shot.visual_transform.framing = Framing::Fill { horizontal: 50, vertical: 50 };
            }
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            theme::apply(&ctx, theme::TEXT, 1.0);
            Self {
                ctx,
                editor,
                second,
                still,
                height: 176.0,
                width: 226.0,
                native_scale: 1.0,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> View {
            let mut preview_y = 0.0;
            let mut offset = 0.0;
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 500.0))),
                events,
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(self.native_scale);
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let (row, _) = ui.allocate_exact_size(vec2(610.0, self.height), Sense::hover());
                    preview_y = row.top();
                    let panel = Rect::from_min_size(row.min + vec2(330.0, 0.0), vec2(self.width, self.height));
                    let panel_id = if self.height < 190.0 { "small-inspector" } else { "large-inspector" };
                    region(ui, panel_id, panel, |ui| {
                        super::super::card(ui, |ui| {
                            self.editor.inspector(ui);
                            let id = ui.make_persistent_id(egui::IdSalt::new("editor-inspector-fields"));
                            offset = egui::scroll_area::State::load(ui.ctx(), id).unwrap().clamped_offset().y;
                        });
                    });
                    ui.allocate_space(vec2(600.0, 520.0));
                });
            });
            let focus_y = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "Horizontal Focus" => Some(text.pos.y),
                _ => None,
            });
            let visible_text = output.shapes.iter().filter_map(|shape| {
                match &shape.shape {
                    egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => {
                        Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
                    }
                    _ => None,
                }
            }).collect();
            output.textures_delta.clear();
            View { preview_y, offset, focus_y, visible_text }
        }

        fn click(&mut self, label: &str) -> View {
            let pos = self.frame(Vec::new()).label_rect(label)
                .unwrap_or_else(|| panic!("{label} is clipped or missing"))
                .center();
            self.click_at(pos)
        }

        fn click_at(&mut self, pos: egui::Pos2) -> View {
            self.frame(vec![Event::PointerMoved(pos), Event::PointerButton {
                pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE,
            }]);
            self.frame(vec![Event::PointerButton {
                pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
            }]);
            self.frame(Vec::new())
        }
    }

    fn wheel(delta: f32, unit: MouseWheelUnit) -> Event {
        Event::MouseWheel {
            unit,
            delta: vec2(0.0, delta),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn inspector_wheel_moves_once_and_does_not_scroll_preview() {
        let mut fixture = Fixture::new();
        fixture.click("Framing");
        let inspector = Event::PointerMoved(pos2(400.0, 95.0));
        let preview = Event::PointerMoved(pos2(150.0, 95.0));
        let initial = fixture.frame(vec![inspector.clone()]);
        let scrolled = fixture.frame(vec![wheel(-1.0, MouseWheelUnit::Line)]);
        let line_speed = fixture.ctx.options(|options| options.input_options.line_scroll_speed);
        assert_eq!(scrolled.offset, line_speed, "one notch should move its entire distance");
        assert_eq!(fixture.frame(Vec::new()).offset, scrolled.offset, "scrolling coasted without wheel input");
        assert_eq!(fixture.frame(vec![preview.clone()]).preview_y, initial.preview_y, "wheel tail leaked into preview");

        let scrolled = fixture.frame(vec![inspector.clone(), wheel(-12.0, MouseWheelUnit::Point)]);
        assert_eq!(scrolled.offset, line_speed + 12.0);
        let bottom = fixture.frame(vec![wheel(-20.0, MouseWheelUnit::Line)]);
        assert!(bottom.offset > scrolled.offset);
        for _ in 0..3 {
            let view = fixture.frame(vec![wheel(-1.0, MouseWheelUnit::Line)]);
            assert_eq!(view.offset, bottom.offset, "the Inspector should stop at its bottom");
            assert_eq!(view.preview_y, initial.preview_y, "scrolling at the edge shifted the preview");
        }
        assert_eq!(fixture.frame(vec![preview]).preview_y, initial.preview_y);
        fixture.frame(vec![wheel(-1.0, MouseWheelUnit::Line)]);
        assert!(fixture.frame(Vec::new()).preview_y < initial.preview_y, "deliberate outside scrolling should still work");
    }

    #[test]
    fn inspector_preserves_same_shot_scroll_and_resets_for_a_different_shot() {
        let mut fixture = Fixture::new();
        fixture.click("Framing");
        fixture.frame(vec![Event::PointerMoved(pos2(400.0, 95.0))]);
        fixture.frame(vec![wheel(-1.0, MouseWheelUnit::Line)]);
        let offset = fixture.frame(Vec::new()).offset;
        assert!(offset > 0.0);

        fixture.editor.revision += 1;
        assert_eq!(fixture.frame(Vec::new()).offset, offset, "same-shot edit discarded scroll");
        fixture.height = 207.0;
        assert_eq!(fixture.frame(Vec::new()).offset, offset, "resizing discarded scroll");

        let first = fixture.editor.selected;
        fixture.editor.selected = Some(fixture.second);
        assert_eq!(fixture.frame(Vec::new()).offset, 0.0, "the second shot should start at the top");
        fixture.editor.selected = first;
        fixture.height = 176.0;
        assert_eq!(fixture.frame(Vec::new()).offset, 0.0, "the original shot kept stale scroll across resize");
    }

    #[test]
    fn camera_audio_shows_gain_and_value_without_scrolling() {
        let mut fixture = Fixture::new();
        for (width, height) in [(220.0, 176.0), (226.0, 210.0), (259.0, 230.0)] {
            fixture.width = width;
            fixture.height = height;
            fixture.click("Timing");
            let view = fixture.click("Camera audio");
            assert_eq!(view.offset, 0.0);
            // DragValue paints its numeric value and unit separately.
            for label in ["Gain", "100", "%"] {
                assert!(view.shows(label), "{label} hidden at {width} by {height}");
            }
        }
    }

    #[test]
    fn portrait_canvas_and_frame_rate_are_visible_without_scrolling() {
        let mut fixture = Fixture::new();
        fixture.height = 210.0;
        fixture.editor.selected = None;
        fixture.editor.history.project.canvas.width = 1080;
        fixture.editor.history.project.canvas.height = 1920;
        fixture.editor.history.project.canvas.fps = 24;

        let view = fixture.frame(Vec::new());
        assert_eq!(view.offset, 0.0);
        for label in ["Canvas", "Portrait · 1080 × 1920", "Frame Rate", "24 fps"] {
            assert!(view.shows(label), "{label} is clipped in Project Settings");
        }
    }

    #[test]
    fn portrait_shots_show_timing_by_default_and_both_fill_focus_controls_in_one_click() {
        for (width, height, scale) in [(220.0, 176.0, 1.0), (226.0, 194.0, 1.25), (259.0, 230.0, 1.5)] {
            let mut fixture = Fixture::new();
            fixture.width = width;
            fixture.height = height;
            fixture.native_scale = scale;
            fixture.editor.history.project.shots[0].visual_transform.framing = Framing::Fit;

            let timing = fixture.frame(Vec::new());
            assert_eq!(timing.offset, 0.0);
            for label in ["Timing", "Framing", "Camera audio", "Source In", "Source Out", "At playhead", "Set In", "Set Out"] {
                assert!(timing.shows(label), "{label} is clipped at {width} by {height}: {:?}", timing.visible_text);
            }
            let framing = fixture.click("Framing");
            assert!(framing.shows("Fit"));
            assert!(!framing.shows("Horizontal Focus"));
            let framing = fixture.click("Fill");
            assert_eq!(framing.offset, 0.0);
            for label in ["Mode", "Fill", "Horizontal Focus", "Vertical Focus"] {
                assert!(framing.shows(label), "{label} is clipped at {width} by {height}");
            }
            assert_eq!(framing.visible_text.iter().filter(|(label, _)| label == "50").count(), 2,
                "both focus values should be visible at {width} by {height}");

            fixture.editor.selected = Some(fixture.still);
            let timing = fixture.frame(Vec::new());
            assert_eq!(timing.offset, 0.0);
            for label in ["Timing", "Framing", "Duration"] {
                assert!(timing.shows(label), "{label} missing from still Timing");
            }
            assert!(!timing.shows("Camera audio"));
            let framing = fixture.click("Framing");
            assert_eq!(framing.offset, 0.0);
            for label in ["Mode", "Fill", "Horizontal Focus", "Vertical Focus"] {
                assert!(framing.shows(label), "{label} missing from still Framing");
            }
        }
    }

    #[test]
    fn compact_asset_timing_shows_the_units_and_both_trim_values_without_scrolling() {
        // The 125% case is the 1100 × 700 review dock below its Media Bin / Inspector switcher.
        for (width, height, scale, input, output) in [
            (281.0, 144.0, 1.25, 604_800, 1_209_600),
            (226.0, 144.0, 1.5, 1, 7),
        ] {
            let mut fixture = Fixture::new();
            fixture.width = width;
            fixture.height = height;
            fixture.native_scale = scale;
            let project = &mut fixture.editor.history.project;
            project.canvas.fps = 25;
            project.assets[0].info.duration = (output + 1) * TICKS_PER_SECOND;
            let range = Span { start: input * TICKS_PER_SECOND, end: output * TICKS_PER_SECOND };
            project.shots[0].range = range;
            let revision = fixture.editor.revision;

            for (unit, rate) in [("Seconds", 1), ("Frames", 25)] {
                let timing = fixture.frame(Vec::new());
                assert_eq!(timing.offset, 0.0);
                let selector = timing.label_rect(unit)
                    .unwrap_or_else(|| panic!("{unit} is clipped at {scale}: {:?}", timing.visible_text));
                assert!(timing.shows("Apply Changes"));
                let field = |label, value| {
                    let name = timing.label_rect(label).unwrap();
                    assert!(selector.bottom() <= name.top());
                    timing.visible_text.iter().find(|(text, rect)| {
                        rect.top() >= name.bottom()
                            && text.split_whitespace().next().and_then(|number| number.parse::<f64>().ok()) == Some(value)
                    }).unwrap_or_else(|| panic!("{label} value is clipped at {scale}: {:?}", timing.visible_text)).1
                };
                let source_in = field("Source In", (input * rate) as f64);
                let source_out = field("Source Out", (output * rate) as f64);
                assert!(source_in.right() < source_out.left(), "trim values overlap at {scale}");
                if unit == "Seconds" {
                    fixture.click("Seconds");
                    fixture.click("Frames");
                }
            }
            assert_eq!(fixture.editor.history.project.shots[0].range, range);
            assert_eq!(fixture.editor.revision, revision);
            assert!(!fixture.editor.history.can_undo());
            fixture.editor.selected = Some(fixture.still);
            let still = fixture.frame(Vec::new());
            assert!(still.shows("Frames") && still.shows("Duration"));
        }
    }

    #[test]
    fn compact_video_trim_recovery_keeps_fields_and_playhead_controls_in_place() {
        let mut fixture = Fixture::new();
        fixture.width = 281.0;
        fixture.height = 144.0;
        fixture.native_scale = 1.25;
        let saved = Span { start: TICKS_PER_SECOND / 4, end: TICKS_PER_SECOND };
        fixture.editor.history.project.shots[0].range = saved;
        let control_rects = |view: &View| {
            ["Apply Changes", "Seconds", "Source In", "Source Out", "At playhead", "Set In", "Set Out"]
                .map(|label| view.label_rect(label)
                    .unwrap_or_else(|| panic!("{label} is clipped: {:?}", view.visible_text)))
        };
        let value_rect = |view: &View, value: f64| {
            let source_out = view.label_rect("Source Out").unwrap();
            view.visible_text.iter().find_map(|(text, rect)| {
                let number = text.strip_suffix(" s").and_then(|text| text.parse::<f64>().ok());
                (rect.left() >= source_out.left() - 0.5 && rect.top() >= source_out.bottom() && number == Some(value))
                    .then_some(*rect)
            }).unwrap_or_else(|| panic!("Source Out {value} is clipped: {:?}", view.visible_text))
        };
        let replace_value = |text: &str| vec![
            Event::Key {
                key: egui::Key::A, physical_key: None, pressed: true, repeat: false,
                modifiers: Modifiers::CTRL | Modifiers::COMMAND,
            },
            Event::Text(text.to_owned()),
        ];
        let enter = Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };

        let before = fixture.frame(Vec::new());
        let rects = control_rects(&before);
        assert_eq!(before.offset, 0.0);
        fixture.click_at(value_rect(&before, 1.0).center());
        fixture.frame(replace_value("0.25"));
        fixture.frame(vec![enter]);
        let invalid = fixture.frame(Vec::new());
        assert_eq!(fixture.editor.history.project.shots[0].range, saved);
        assert!(!fixture.editor.history.can_undo());
        assert_eq!(control_rects(&invalid), rects);
        let message = "The end must come after the start.";
        let error = invalid.label_rect(message).expect("validation message is fully visible");
        assert!(error.top() >= rects[6].bottom());
        assert_eq!(invalid.offset, 0.0);

        fixture.click_at(value_rect(&invalid, 0.25).center());
        fixture.frame(replace_value("0.75"));
        let recovered = fixture.click("Apply Changes");
        assert_eq!(fixture.editor.history.project.shots[0].range, Span { start: saved.start, end: 3 * TICKS_PER_SECOND / 4 });
        assert!(fixture.editor.history.can_undo());
        assert_eq!(control_rects(&recovered), rects);
        assert!(!recovered.shows(message));
        assert_eq!(recovered.offset, 0.0);
    }

    #[test]
    fn changing_trim_units_preserves_a_draft_and_rejects_a_reversed_range() {
        let mut fixture = Fixture::new();
        let saved = Span { start: TICKS_PER_SECOND / 2, end: TICKS_PER_SECOND };
        fixture.editor.history.project.shots[0].range = saved;
        fixture.frame(Vec::new());
        let Some(Properties::Shot { output, .. }) = &mut fixture.editor.inspector.properties else {
            panic!("video draft is missing");
        };
        *output = 0.25;

        fixture.click("Seconds");
        fixture.click("Frames");
        fixture.click("Apply Changes");
        assert_eq!(fixture.editor.history.project.shots[0].range, saved);
        assert_eq!(fixture.editor.inspector.validation_error.as_deref(), Some("The end must come after the start."));

        fixture.click("Frames");
        fixture.click("Seconds");
        let Some(Properties::Shot { output, .. }) = &mut fixture.editor.inspector.properties else {
            panic!("video draft is missing");
        };
        assert_eq!(*output, 0.25);
        *output = 0.75;
        fixture.click("Apply Changes");
        assert_eq!(fixture.editor.history.project.shots[0].range, Span {
            start: saved.start,
            end: TICKS_PER_SECOND * 3 / 4,
        });
        assert!(fixture.editor.inspector.validation_error.is_none());
    }

    #[test]
    fn short_wide_portrait_inspector_keeps_both_focus_values_visible() {
        let mut fixture = Fixture::new();
        fixture.width = 420.0;
        fixture.height = 146.0;
        fixture.native_scale = 1.25;
        fixture.editor.history.project.shots[0].visual_transform.framing = Framing::Fit;
        fixture.frame(Vec::new());
        fixture.click("Framing");
        let view = fixture.click("Fill");
        for label in ["Mode", "Fill", "Horizontal Focus", "Vertical Focus"] {
            assert!(view.shows(label), "{label} is clipped: {:?}", view.visible_text);
        }
        assert_eq!(view.visible_text.iter().filter(|(label, _)| label == "50").count(), 2);
    }

    fn sound_occurrence(fixture: &mut Fixture, name: &str, duration: u64) -> Selection {
        let project = &mut fixture.editor.history.project;
        let asset = project.import(PathBuf::from(name), AssetInfo {
            kind: AssetKind::Audio, fps_milli: None, duration, width: 0, height: 0,
        }).unwrap();
        Selection::Sound(project.add_sound(asset, SoundRole::Music, 0).unwrap())
    }

    #[test]
    fn sound_timing_is_one_click_away_in_compact_inspectors() {
        for (width, height, scale) in [(200.0, 176.0, 1.0), (226.0, 194.0, 1.25), (259.0, 230.0, 1.5)] {
            let mut fixture = Fixture::new();
            fixture.width = width;
            fixture.height = height;
            fixture.native_scale = scale;
            fixture.editor.selected = Some(sound_occurrence(&mut fixture, "Music bed.wav", 4 * TICKS_PER_SECOND));

            let mix = fixture.frame(Vec::new());
            assert_eq!(mix.offset, 0.0);
            for label in ["Mix", "Timing", "Start on Timeline", "Gain", "Click to type", "Fade in", "Fade out"] {
                assert!(mix.shows(label), "{label} is clipped in Mix at {width} by {height}: {:?}", mix.visible_text);
            }
            let timing = fixture.click("Timing");
            assert_eq!(timing.offset, 0.0);
            for label in ["Source In", "Source Out", "Set Out at Playhead"] {
                assert!(timing.shows(label), "{label} is clipped in Timing at {width} by {height}: {:?}", timing.visible_text);
            }
            assert!(fixture.click("Mix").shows("Gain"));
        }
    }

    #[test]
    fn trim_sound_at_picture_end_respects_the_existing_start_and_source_in() {
        let mut fixture = Fixture::new();
        fixture.height = 260.0;
        let selection = sound_occurrence(&mut fixture, "Long music bed.wav", 16 * TICKS_PER_SECOND);
        let project = &mut fixture.editor.history.project;
        project.title("Picture until 12 seconds".into(), 12 * TICKS_PER_SECOND - project.visual_duration()).unwrap();
        let sound = &mut project.sounds[0];
        sound.at = 2 * TICKS_PER_SECOND;
        sound.range.start = TICKS_PER_SECOND;
        assert_eq!(project.visual_duration(), 12 * TICKS_PER_SECOND);
        assert_eq!(project.duration(), 17 * TICKS_PER_SECOND);
        fixture.editor.selected = Some(selection);
        fixture.editor.playhead = 12 * TICKS_PER_SECOND;

        fixture.click("Timing");
        fixture.click("Set Out at Playhead");
        let edited = &fixture.editor.history.project;
        assert_eq!(edited.duration(), edited.visual_duration());
        assert_eq!(edited.sounds[0].at, 2 * TICKS_PER_SECOND);
        assert_eq!(edited.sounds[0].range, Span { start: TICKS_PER_SECOND, end: 11 * TICKS_PER_SECOND });
    }

    #[test]
    fn sound_tabs_keep_pending_changes_and_reset_for_another_occurrence() {
        let mut fixture = Fixture::new();
        fixture.height = 250.0;
        let first = sound_occurrence(&mut fixture, "Music bed.wav", 4 * TICKS_PER_SECOND);
        let second = sound_occurrence(&mut fixture, "Voiceover.wav", TICKS_PER_SECOND);
        fixture.editor.selected = Some(first);
        fixture.frame(Vec::new());
        let Some(Properties::Sound { gain, fade, .. }) = &mut fixture.editor.inspector.properties else {
            panic!("expected sound mix");
        };
        *gain = 0.2;
        fade[1] = 0.5;
        fixture.click("Timing");
        let Some(Properties::Sound { output, .. }) = &mut fixture.editor.inspector.properties else {
            panic!("expected sound timing");
        };
        *output = 2.0;
        fixture.click("Apply Changes");
        let edited = &fixture.editor.history.project.sounds[0];
        assert_eq!(edited.gain, 0.2);
        assert_eq!(edited.range.end, 2 * TICKS_PER_SECOND);
        assert_eq!(edited.audio_fade.unwrap().fade_out, TICKS_PER_SECOND / 2);

        fixture.editor.selected = Some(second);
        let mix = fixture.frame(Vec::new());
        assert!(mix.shows("Gain"));
        assert!(!mix.shows("Source Out"));
        let timing = fixture.click("Timing");
        assert!(timing.shows("Source Out"));
        assert!(matches!(fixture.editor.inspector.properties, Some(Properties::Sound { output: 1.0, gain: 1.0, .. })));
    }

    #[test]
    fn custom_canvas_reopens_and_switches_to_a_preset_at_the_same_rate() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("Custom canvas.cvproj");
        let custom = Canvas { width: 1728, height: 1080, fps: 25 };
        let mut project = Project::default();
        project.canvas = custom;
        project.title("Custom output".into(), TICKS_PER_SECOND)?;
        project.save(&file)?;

        let mut fixture = Fixture::new();
        fixture.editor.history = cv_core::editor::History::new(Project::load(&file)?);
        fixture.editor.selected = None;
        let view = fixture.frame(Vec::new());
        assert!(view.shows("Custom"));
        assert!(view.shows("1728") && view.shows("1080"));
        assert!(view.shows("25 fps") && view.shows("Apply Project Settings"), "{:?}", view.visible_text);
        let width = view.label_rect("Width (px)").unwrap();
        let height = view.label_rect("Height (px)").unwrap();
        assert!(width.right() < height.left());
        assert!((width.top() - height.top()).abs() < 1.0);
        assert_eq!(fixture.editor.history.project.canvas, custom);

        fixture.click("Custom");
        let preset = fixture.click("Landscape · 1080p");
        assert!(!preset.shows("Width (px)") && !preset.shows("Height (px)"));
        fixture.click("Apply Project Settings");
        assert_eq!(fixture.editor.history.project.canvas, Canvas { width: 1920, height: 1080, fps: 25 });
        assert_eq!(fixture.editor.history.project.shots, project.shots);
        fixture.editor.undo(&fixture.ctx);
        assert!(fixture.frame(Vec::new()).shows("1728"));
        assert_eq!(fixture.editor.history.project.canvas, custom);
        Ok(())
    }

    #[test]
    fn custom_canvas_validation_keeps_the_edit_and_accepts_640_by_360() {
        let mut fixture = Fixture::new();
        fixture.height = 284.0;
        fixture.editor.selected = None;
        let original = fixture.editor.history.project.clone();
        fixture.click("Portrait · 720 × 1280");
        fixture.click("Custom");
        for (width, height, message) in [
            ("", "360", "Enter whole numbers for width and height."),
            ("640.5", "360", "Enter whole numbers for width and height."),
            ("10", "360", "Width and height must each be between 16 and 8192 px."),
            ("9000", "360", "Width and height must each be between 16 and 8192 px."),
            ("641", "360", "Width and height must both be even."),
            ("640", "361", "Width and height must both be even."),
        ] {
            let draft = fixture.editor.inspector.canvas.as_mut().unwrap();
            draft.width = width.into();
            draft.height = height.into();
            assert!(fixture.frame(Vec::new()).shows(message));
            fixture.click("Apply Project Settings");
            assert_eq!(fixture.editor.history.project, original);
        }
        let draft = fixture.editor.inspector.canvas.as_mut().unwrap();
        draft.width = "640".into();
        draft.height = "360".into();
        fixture.click("30 fps");
        fixture.click("25 fps");
        assert_eq!(fixture.editor.history.project.canvas, original.canvas);
        fixture.click("Apply Project Settings");
        let mut expected = original;
        expected.canvas = Canvas { width: 640, height: 360, fps: 25 };
        assert_eq!(fixture.editor.history.project, expected);
    }

    #[test]
    fn match_source_size_uses_the_bin_then_the_timeline_without_changing_rate() -> Result<()> {
        let mut fixture = Fixture::new();
        fixture.editor.selected = None;
        let project = &mut fixture.editor.history.project;
        let still = project.import(PathBuf::from("Selected landscape.png"), AssetInfo {
            kind: AssetKind::Image, fps_milli: None, duration: 0, width: 640, height: 360,
        })?;
        let invalid = project.import(PathBuf::from("Odd source.mp4"), AssetInfo {
            kind: AssetKind::Video, fps_milli: Some(25_000), duration: TICKS_PER_SECOND, width: 641, height: 360,
        })?;
        fixture.editor.selected_asset = Some(invalid);
        assert_eq!(fixture.editor.canvas_source().unwrap().id, invalid);
        fixture.click("Portrait · 720 × 1280");
        fixture.click("Match Source Size");
        assert_eq!(fixture.editor.inspector.canvas.as_ref().unwrap().preset, Some(2));

        fixture.editor.selected_asset = Some(still);
        if !fixture.frame(Vec::new()).shows("Match Source Size") {
            fixture.click("Portrait · 720 × 1280");
        }
        fixture.click("Match Source Size");
        let draft = fixture.editor.inspector.canvas.as_ref().unwrap().value().unwrap();
        assert_eq!(draft, Canvas { width: 640, height: 360, fps: 30 });
        assert_eq!(fixture.editor.history.project.canvas, Canvas { width: 720, height: 1280, fps: 30 });
        fixture.click("Apply Project Settings");
        assert_eq!(fixture.editor.history.project.canvas, draft);

        fixture.editor.selected_asset = None;
        fixture.click("Custom");
        fixture.click("Match Source Size");
        let draft = fixture.editor.inspector.canvas.as_ref().unwrap().value().unwrap();
        assert_eq!(draft, Canvas { width: 1280, height: 720, fps: 30 });
        Ok(())
    }

    #[test]
    fn pending_edit_header_keeps_portrait_framing_controls_in_place() {
        let mut fixture = Fixture::new();
        fixture.height = 350.0;
        for (width, horizontal) in [(210.0, 60), (226.0, 65), (250.0, 70), (280.0, 75), (315.0, 80)] {
            fixture.width = width;
            let clean = fixture.click("Framing").focus_y.unwrap();
            let framing = Framing::Fill { horizontal, vertical: 50 };
            let Some(Properties::Shot { visual_transform, .. }) = &mut fixture.editor.inspector.properties else {
                panic!("the selected shot should have editable framing");
            };
            visual_transform.framing = framing;
            let pending = fixture.frame(Vec::new()).focus_y.unwrap();
            assert_eq!(pending, clean, "the pending edit moved the focus control at width {width}");
            fixture.click("Timing");
            assert_eq!(fixture.click("Framing").focus_y.unwrap(), clean);
            let Some(Properties::Shot { visual_transform, .. }) = &fixture.editor.inspector.properties else {
                panic!("switching tabs should retain the selected shot");
            };
            assert_eq!(visual_transform.framing, framing);

            let applied = fixture.click("Apply Changes");
            assert_eq!(applied.focus_y.unwrap(), clean, "committing the edit moved the focus control at width {width}");
            assert_eq!(fixture.editor.history.project.shots[0].visual_transform.framing, framing);
        }
    }
}
