//! The destination lane belongs to the selected media source.
use super::{precise_clock, role_name};
use cv_core::editor::{Id, Project, SoundRole};
use eframe::egui::{self, Ui};
use std::{collections::HashMap, path::Path};

const LANES: [SoundRole; 3] = [SoundRole::Music, SoundRole::Voice, SoundRole::Effect];

#[derive(Default)]
pub(super) struct BinLanes {
    chosen: HashMap<Id, SoundRole>,
}

impl BinLanes {
    pub(super) fn role(&self, project: &Project, id: Id) -> SoundRole {
        if let Some(&role) = self.chosen.get(&id) {
            return role;
        }
        let mut used = project.sounds.iter().filter(|sound| sound.asset == id).map(|sound| sound.role);
        if let Some(role) = used.next() {
            return if used.all(|other| other == role) { role } else { SoundRole::Music };
        }
        project.asset(id).and_then(|asset| suggested_lane(&asset.path)).unwrap_or(SoundRole::Music)
    }

    pub(super) fn choose(&mut self, id: Id, role: SoundRole) {
        self.chosen.insert(id, role);
    }

    pub(super) fn retain(&mut self, project: &Project) {
        self.chosen.retain(|&id, _| project.asset(id).is_some());
    }
}

fn suggested_lane(path: &Path) -> Option<SoundRole> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let mut suggestion = None;
    let mut previous = "";
    for word in stem.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()) {
        let role = match word {
            "voiceover" | "narration" => Some(SoundRole::Voice),
            "over" if previous == "voice" => Some(SoundRole::Voice),
            "music" | "bed" => Some(SoundRole::Music),
            "effect" | "effects" | "foley" | "sfx" => Some(SoundRole::Effect),
            _ => None,
        };
        previous = word;
        if let Some(role) = role {
            if suggestion.is_some_and(|earlier| earlier != role) {
                return None;
            }
            suggestion = Some(role);
        }
    }
    suggestion
}

pub(super) fn picker(ui: &mut Ui, id: Id, current: SoundRole, compact: bool) -> Option<SoundRole> {
    let mut chosen = None;
    let options = |ui: &mut Ui| {
        for role in LANES {
            if ui.selectable_label(current == role, role_name(role)).clicked() {
                chosen = Some(role);
            }
        }
    };
    if compact {
        egui::ComboBox::from_id_salt(("editor-bin-lane-compact", id))
            .width(65.0)
            .selected_text(role_name(current))
            .show_ui(ui, options)
            .response
            .on_hover_text("Lane for the selected source");
    } else {
        ui.push_id(("editor-bin-lane", id), |ui| ui.horizontal_wrapped(options));
    }
    chosen
}

pub(super) fn button_width(ui: &Ui, text: &str) -> f32 {
    let label = ui.painter().layout_no_wrap(
        text.to_owned(), egui::TextStyle::Button.resolve(ui.style()), egui::Color32::PLACEHOLDER,
    );
    (label.size().x + 2.0 * ui.spacing().button_padding.x).max(ui.spacing().interact_size.x)
}

pub(super) fn add_at_playhead(ui: &mut Ui, enabled: bool, at: u64, following_width: f32) -> egui::Response {
    let time = precise_clock(at);
    let timed_label = format!("Add at {time}");
    let compact = button_width(ui, &timed_label) + following_width > ui.available_size_before_wrap().x;
    let label = if compact { "Add here".to_owned() } else { timed_label };
    let description = format!("Place the selected sound at the playhead ({time}).");
    let button = ui.add_enabled(enabled, egui::Button::new(label));
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, format!("Add sound at {time}")));
    if compact && button.has_focus() {
        button.show_tooltip_text(description);
        button
    } else {
        button.on_hover_text(description)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::workbench::Workbench;
    use cv_core::editor::{AssetInfo, AssetKind, TICKS_PER_SECOND};

    fn source(project: &mut Project, name: &str) -> Id {
        project.import(name.into(), AssetInfo {
            kind: AssetKind::Audio,
            fps_milli: None,
            duration: TICKS_PER_SECOND,
            width: 0,
            height: 0,
        }).unwrap()
    }

    #[test]
    fn suggests_only_clear_filename_cues() {
        for (file, expected) in [
            ("Voiceover.wav", Some(SoundRole::Voice)),
            ("Take 4 - VOICE OVER.wav", Some(SoundRole::Voice)),
            ("Dialogue_Narration-02.wav", Some(SoundRole::Voice)),
            ("Night drive music.wav", Some(SoundRole::Music)),
            ("Opening-bed.wav", Some(SoundRole::Music)),
            ("Cut effect.wav", Some(SoundRole::Effect)),
            ("ROOM_FOLEY.wav", Some(SoundRole::Effect)),
            ("narration music bed.wav", None),
            ("room effect voiceover.wav", None),
            ("embedded recording.wav", None),
            ("music/Take 4.wav", None),
        ] {
            assert_eq!(suggested_lane(Path::new(file)), expected, "{file}");
        }
    }

    #[test]
    fn normal_add_uses_the_asset_pick_and_drag_updates_only_that_source() {
        let ctx = egui::Context::default();
        let mut editor = Workbench::default();
        let music = source(&mut editor.history.project, "Night drive music.wav");
        let voice = source(&mut editor.history.project, "Voiceover.wav");
        let generic = source(&mut editor.history.project, "untitled.wav");
        editor.bin_lanes.choose(music, SoundRole::Effect);
        editor.place_asset(music, None, None, &ctx);
        editor.place_asset(voice, None, None, &ctx);
        editor.place_asset(generic, None, None, &ctx);
        editor.place_asset(generic, None, Some(SoundRole::Voice), &ctx);
        editor.place_asset(music, None, None, &ctx);
        editor.place_asset(generic, None, None, &ctx);
        assert_eq!(editor.history.project.sounds.iter().map(|sound| (sound.asset, sound.role)).collect::<Vec<_>>(),
            [(music, SoundRole::Effect), (voice, SoundRole::Voice), (generic, SoundRole::Music),
             (generic, SoundRole::Voice), (music, SoundRole::Effect), (generic, SoundRole::Voice)]);
    }

    #[test]
    fn project_reload_recovers_a_consistent_existing_lane_and_defaults_for_multiple_lanes() {
        let mut project = Project::default();
        let generic = source(&mut project, "untitled.wav");
        let voice = source(&mut project, "Voiceover.wav");
        project.add_sound(generic, SoundRole::Effect, 0).unwrap();
        project.add_sound(generic, SoundRole::Effect, TICKS_PER_SECOND).unwrap();
        project.add_sound(voice, SoundRole::Music, 0).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Test.cvproj");
        project.save(&path).unwrap();
        let mut loaded = Project::load(&path).unwrap();
        let mut lanes = BinLanes::default();
        assert_eq!(lanes.role(&loaded, generic), SoundRole::Effect);
        assert_eq!(lanes.role(&loaded, voice), SoundRole::Music);
        loaded.add_sound(generic, SoundRole::Voice, 0).unwrap();
        assert_eq!(lanes.role(&loaded, generic), SoundRole::Music);
        lanes.choose(generic, SoundRole::Voice);
        assert_eq!(lanes.role(&loaded, generic), SoundRole::Voice);
    }

    #[test]
    fn lane_picker_labels_and_choice_stay_visible_on_compact_and_wide_bins() {
        use egui::{pos2, vec2, Event, Modifiers, PointerButton, Rect};

        for (width, compact) in [(120.0, true), (360.0, false)] {
            let ctx = egui::Context::default();
            let draw = |events, current| {
                let mut picked = None;
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 240.0))),
                    events,
                    ..Default::default()
                }, |ui| {
                    picked = picker(ui, 42, current, compact);
                });
                frame.textures_delta.clear();
                let labels = frame.shapes.into_iter().filter_map(|shape| {
                    match &shape.shape {
                        egui::Shape::Text(text) if shape.clip_rect.contains_rect(text.visual_bounding_rect()) => {
                            Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
                        }
                        _ => None,
                    }
                }).collect::<Vec<_>>();
                (labels, picked)
            };
            let click = |pos, lane| {
                draw(vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE,
                }], lane);
                draw(vec![Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
                }], lane)
            };
            let current = SoundRole::Music;
            let (closed, _) = draw(Vec::new(), current);
            let music_pos = closed.iter().find(|(label, _)| label == "Music")
                .expect("the selected lane is visible").1.center();
            let menu = if compact {
                click(music_pos, current);
                draw(Vec::new(), current).0
            } else {
                closed
            };
            for label in ["Music", "Voice", "Effects"] {
                assert!(menu.iter().any(|(shown, _)| shown == label), "missing {label} at width {width}: {menu:?}");
            }
            let voice_pos = menu.iter().find(|(shown, _)| shown == "Voice").unwrap().1.center();
            let chosen = click(voice_pos, current).1.expect("click should choose a lane");
            assert_eq!(chosen, SoundRole::Voice);
        }
    }

    #[test]
    fn media_bin_shows_or_announces_the_same_exact_time_that_it_inserts() {
        use egui::{pos2, vec2, Event, Key, Modifiers, PointerButton, Rect};

        let at = 43_333_333;
        let exact = "00:04.3333333";
        for (width, tabbed, visible) in [(300.0, false, "Add at 00:04.3333333"), (200.0, true, "Add here")] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            crate::theme::install_fonts(&ctx);
            crate::theme::apply(&ctx, egui::Color32::LIGHT_BLUE, 1.0);
            let mut editor = Workbench::default();
            let audio = source(&mut editor.history.project, "Door sound.wav");
            editor.history.project.color([55, 85, 142], 8 * TICKS_PER_SECOND).unwrap();
            editor.selected_asset = Some(audio);
            editor.bin_lanes.choose(audio, SoundRole::Effect);
            editor.playhead = at;
            let frame = eframe::Frame::_new_kittest();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 660.0));
            let labels = |output: &egui::FullOutput, value: &str| {
                output.shapes.iter().find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return None; };
                    let bounds = text.visual_bounding_rect();
                    (text.galley.text() == value && shape.clip_rect.intersect(screen).contains_rect(bounds))
                        .then_some(bounds)
                })
            };
            let mut draw = |events| {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| editor.bin(ui, &frame, tabbed));
                output.textures_delta.clear();
                output
            };
            let output = draw(Vec::new());
            let add = labels(&output, visible).unwrap_or_else(|| panic!("missing {visible} at {width}"));
            let accessible = format!("Add sound at {exact}");
            assert!(output.platform_output.accesskit_update.as_ref().unwrap().nodes.iter().any(|(_, node)| {
                node.role() == egui::Role::Button && node.label() == Some(accessible.as_str())
            }));
            if tabbed {
                assert!(labels(&output, exact).is_none(), "no duplicate permanent timestamp");
                let tooltip = format!("Place the selected sound at the playhead ({exact}).");
                let tab = |pressed| Event::Key {
                    key: Key::Tab, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
                };
                let mut found = false;
                for _ in 0..8 {
                    draw(vec![tab(true)]);
                    let output = draw(vec![tab(false)]);
                    found = output.shapes.iter().any(|shape| {
                        matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == tooltip.as_str())
                    });
                    if found { break; }
                }
                assert!(found, "keyboard focus should show the exact time without hover");
            }
            for pressed in [true, false] {
                draw(vec![Event::PointerMoved(add.center()), Event::PointerButton {
                    pos: add.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
            let sounds = &editor.history.project.sounds;
            assert_eq!(sounds.len(), 1);
            assert_eq!((sounds[0].asset, sounds[0].role, sounds[0].at), (audio, SoundRole::Effect, at));
        }
    }

    #[test]
    fn undo_import_does_not_apply_a_previous_choice_to_a_reused_id() {
        let ctx = egui::Context::default();
        let mut editor = Workbench::default();
        let first = editor.change(&ctx, |project| Ok(source(project, "First.wav"))).unwrap();
        editor.bin_lanes.choose(first, SoundRole::Effect);
        editor.undo(&ctx);
        let second = editor.change(&ctx, |project| Ok(source(project, "Voiceover.wav"))).unwrap();
        assert_eq!(first, second);
        assert_eq!(editor.bin_lanes.role(&editor.history.project, second), SoundRole::Voice);
    }
}
