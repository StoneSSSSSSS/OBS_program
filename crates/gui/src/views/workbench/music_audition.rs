//! Repeated A/B listening over a private preview of the selected music occurrence.
use super::{clock, filename, preview, Notice, Workbench};
use crate::{native_player::{EditorSegment, NativePlayer}, theme};
use anyhow::{ensure, Context as _, Result};
use cv_core::editor::{Id, Project, Sound, SoundRole, Span, TICKS_PER_SECOND};
use eframe::egui::{self, RichText};
use std::{sync::Arc, time::Duration};

const PASSAGE_LENGTH: u64 = 5 * TICKS_PER_SECOND;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Original,
    Alternate,
}

pub(super) enum MusicAudition {
    ChooseOccurrence,
    Compare(Box<Audition>),
}

pub(super) struct Audition {
    sound: Id,
    target: String,
    passage: Span,
    excerpt: Project,
    original_gain: f64,
    alternate_gain: f64,
    listening: Choice,
    original: Option<Arc<EditorSegment>>,
    alternate: Option<Arc<EditorSegment>>,
    task: Option<preview::Worker<Arc<EditorSegment>>>,
    player: Option<NativePlayer>,
    playing: bool,
    error: Option<String>,
}

impl Audition {
    fn new(project: &Project, sound: Id, at: u64, draft_gain: Option<f64>) -> Result<Self> {
        let music = project.sounds.iter().find(|clip| clip.id == sound && clip.role == SoundRole::Music)
            .context("Choose a Music occurrence to compare.")?;
        let end = music.at + music.range.len();
        // Use the last complete passage when the playhead is at or near the end.
        let start = if at >= end.saturating_sub(TICKS_PER_SECOND) {
            end.saturating_sub(PASSAGE_LENGTH).max(music.at)
        } else {
            at.max(music.at)
        };
        let passage = Span { start, end: start.saturating_add(PASSAGE_LENGTH).min(end) };
        let mut excerpt = project.slice(passage)?;
        // The comparison plays audio only. Keep the source trims, fades, and
        // audio routing, while omitting full-size pictures and captions.
        excerpt.canvas.width = 640;
        excerpt.canvas.height = 360;
        excerpt.captions.clear();
        let original_gain = music.gain;
        let alternate_gain = draft_gain.filter(|&gain| gain != original_gain)
            .unwrap_or_else(|| if original_gain > 0.0 { original_gain / 2.0 } else { 0.125 });
        Ok(Self {
            sound, target: music_label(project, music), passage, excerpt, original_gain, alternate_gain,
            listening: Choice::Original, original: None, alternate: None, task: None,
            player: None, playing: false, error: None,
        })
    }

    fn passage_label(&self) -> String {
        format!("Loop {} to {}", clock(self.passage.start), clock(self.passage.end))
    }

    fn variant(&self, choice: Choice) -> Result<Project> {
        let mut project = self.excerpt.clone();
        let music = project.sounds.iter_mut().find(|clip| clip.id == self.sound)
            .context("The passage does not contain the selected music.")?;
        music.gain = match choice {
            Choice::Original => self.original_gain,
            Choice::Alternate => self.alternate_gain,
        };
        Ok(project)
    }

    fn play(&mut self, ctx: &egui::Context, choice: Choice) {
        if self.task.is_some() { return; }
        self.listening = choice;
        self.error = None;
        let cached = match choice {
            Choice::Original => &self.original,
            Choice::Alternate => &self.alternate,
        };
        if let Some(segment) = cached.clone() {
            self.play_segment(ctx, segment);
        } else {
            self.stop();
            match self.variant(choice).and_then(|project| preview::render_audition(ctx, project)) {
                Ok(task) => self.task = Some(task),
                Err(error) => self.error = Some(format!("{error:#}")),
            }
        }
    }

    fn play_segment(&mut self, ctx: &egui::Context, segment: Arc<EditorSegment>) {
        let player = self.player.get_or_insert_with(|| NativePlayer::for_editor(ctx.clone()));
        player.load_editor_segment(segment, 0.0, false);
        self.playing = true;
    }

    fn stop(&mut self) {
        if let Some(player) = &self.player { player.clear(); }
        self.playing = false;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.task.as_ref().and_then(preview::Worker::result) {
            self.task = None;
            match result {
                Ok(segment) => {
                    match self.listening {
                        Choice::Original => self.original = Some(segment.clone()),
                        Choice::Alternate => self.alternate = Some(segment.clone()),
                    }
                    self.play_segment(ctx, segment);
                }
                Err(error) => self.error = Some(format!("{error:#}")),
            }
        }
        if let Some(player) = self.player.as_ref().filter(|_| self.playing) {
            let state = player.state();
            if let Some(error) = state.error {
                self.stop();
                self.error = Some(error);
            } else {
                if state.ended { player.set_paused(false); }
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        }
    }

    fn set_alternate(&mut self, gain: f64) {
        if self.alternate_gain != gain {
            if self.listening == Choice::Alternate { self.stop(); }
            self.alternate = None;
            self.alternate_gain = gain;
            self.error = None;
        }
    }
}

impl Drop for Audition {
    fn drop(&mut self) {
        self.stop();
    }
}

fn music_occurrences(project: &Project) -> impl Iterator<Item = &Sound> {
    project.sounds.iter().filter(|sound| sound.role == SoundRole::Music)
}

fn music_label(project: &Project, sound: &Sound) -> String {
    let name = project.asset(sound.asset).map_or_else(|| "Missing media".into(), |asset| filename(&asset.path));
    format!("{} · {name}", clock(sound.at))
}

impl Workbench {
    pub(super) fn music_audition_menu(&mut self, ui: &mut egui::Ui) {
        if music_occurrences(&self.history.project).next().is_none() { return; }
        ui.separator();
        if ui.button("Compare Music Gain…").clicked() {
            ui.close();
            if let Err(error) = self.open_music_audition() {
                self.notice = Some(Notice::Error(format!("{error:#}")));
            }
        }
    }

    fn open_music_audition(&mut self) -> Result<()> {
        let (first, has_more) = {
            let mut music = music_occurrences(&self.history.project);
            let Some(first) = music.next().map(|sound| sound.id) else { return Ok(()); };
            (first, music.next().is_some())
        };
        if has_more {
            self.pause();
            self.music_audition = Some(MusicAudition::ChooseOccurrence);
            Ok(())
        } else {
            self.begin_project_music_audition(first)
        }
    }

    fn begin_project_music_audition(&mut self, id: Id) -> Result<()> {
        let draft_gain = self.inspector.audition_draft_gain(id, self.revision);
        self.begin_music_audition(id, draft_gain)
    }

    pub(super) fn begin_music_audition(&mut self, sound: Id, draft_gain: Option<f64>) -> Result<()> {
        let audition = Audition::new(&self.history.project, sound, self.playhead, draft_gain)?;
        self.pause();
        self.music_audition = Some(MusicAudition::Compare(Box::new(audition)));
        Ok(())
    }

    fn music_occurrence_prompt(&mut self, ctx: &egui::Context) {
        let mut chosen = None;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("editor-music-audition-choice")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 36.0).clamp(180.0, 340.0));
            ui.heading("Choose Music to Compare");
            let project = &self.history.project;
            let mut music: Vec<_> = music_occurrences(project).collect();
            music.sort_unstable_by_key(|sound| (sound.at, sound.id));
            egui::ScrollArea::vertical().max_height(250.0).show(ui, |ui| {
                for (index, sound) in music.into_iter().enumerate() {
                    let label = format!("#{} · {:.1}% · {}", index + 1, sound.gain * 100.0, music_label(project, sound));
                    if ui.add(egui::Button::new(label.as_str()).truncate()).on_hover_text(label.as_str()).clicked() {
                        chosen = Some(sound.id);
                    }
                }
            });
            cancel = ui.button("Cancel").clicked();
        });
        if cancel || modal.should_close() {
            self.music_audition = None;
            ctx.request_repaint();
        } else if let Some(id) = chosen {
            if let Err(error) = self.begin_project_music_audition(id) {
                self.music_audition = None;
                self.notice = Some(Notice::Error(format!("{error:#}")));
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn music_audition_prompt(&mut self, ctx: &egui::Context) {
        if matches!(self.music_audition, Some(MusicAudition::ChooseOccurrence)) {
            self.music_occurrence_prompt(ctx);
            return;
        }
        let Some(MusicAudition::Compare(audition)) = &mut self.music_audition else { return; };
        audition.poll(ctx);
        let mut decision = None;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("editor-music-audition")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 36.0).clamp(180.0, 340.0));
            ui.heading("Compare Music Gain");
            ui.add(egui::Label::new(audition.target.as_str()).truncate()).on_hover_text(audition.target.as_str());
            ui.label(audition.passage_label());
            ui.horizontal_wrapped(|ui| {
                let field = ui.label("Alternate gain");
                let mut percent = audition.alternate_gain * 100.0;
                let response = ui.add_enabled(audition.task.is_none(),
                    egui::DragValue::new(&mut percent).range(0.0..=200.0).speed(1.0)
                        .suffix("%").max_decimals(1).update_while_editing(false))
                    .labelled_by(field.id).on_hover_text("Click to type a percentage");
                if response.changed() { audition.set_alternate(percent / 100.0); }
            });
            ui.horizontal_wrapped(|ui| {
                let original = format!("Play Original ({:.1}%)", audition.original_gain * 100.0);
                let can_play = audition.task.is_none();
                if ui.add_enabled(can_play, egui::Button::new(original)).clicked() {
                    audition.play(ctx, Choice::Original);
                }
                if ui.add_enabled(can_play, egui::Button::new("Play Alternate")).clicked() {
                    audition.play(ctx, Choice::Alternate);
                }
                if ui.add_enabled(audition.playing, egui::Button::new("Stop Playback")).clicked() {
                    audition.stop();
                }
            });
            if let Some(error) = &audition.error {
                egui::ScrollArea::vertical().max_height(70.0).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(error).color(theme::DANGER)).wrap());
                });
            } else if audition.task.is_some() {
                ui.label("Preparing the passage…");
            } else if audition.playing {
                ui.label(match audition.listening { Choice::Original => "Original · Looping", Choice::Alternate => "Alternate · Looping" });
            } else {
                ui.label("Choose a gain to hear the passage.");
            }
            ui.horizontal_wrapped(|ui| {
                let can_choose = audition.task.is_none();
                if ui.add_enabled(can_choose, egui::Button::new("Keep Original")).clicked() {
                    decision = Some(Choice::Original);
                }
                if ui.add_enabled(can_choose, egui::Button::new("Use Alternate")).clicked() {
                    decision = Some(Choice::Alternate);
                }
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel || modal.should_close() {
            self.finish_music_audition(ctx, None);
        } else if decision.is_some() {
            self.finish_music_audition(ctx, decision);
        }
    }

    fn finish_music_audition(&mut self, ctx: &egui::Context, decision: Option<Choice>) {
        let Some(MusicAudition::Compare(audition)) = self.music_audition.take() else { return; };
        let (id, gain, original) = (audition.sound, audition.alternate_gain, audition.original_gain);
        drop(audition);
        if decision != Some(Choice::Alternate) || gain == original { return; }
        if self.change(ctx, |project| {
            let target = project.sounds.iter_mut().find(|sound| sound.id == id && sound.role == SoundRole::Music)
                .context("Choose a Music occurrence to apply this gain.")?;
            ensure!(target.gain == original, "The original gain changed. Compare it again before applying.");
            target.gain = gain;
            Ok(())
        }).is_some() {
            self.inspector.keep_audition_gain(id, gain, self.revision);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Selection;
    use cv_core::editor::{AssetInfo, AssetKind, AudioFade};
    use std::path::PathBuf;

    const S: u64 = TICKS_PER_SECOND;

    fn tutorial_project() -> Result<(Project, Id)> {
        let mut project = Project::default();
        project.color([20, 50, 75], 12 * S)?;
        let info = AssetInfo { kind: AssetKind::Audio, fps_milli: None, duration: 10 * S, width: 0, height: 0 };
        let music = project.import("music.wav".into(), info)?;
        let voice = project.import("voice.wav".into(), info)?;
        let fx = project.import("click.wav".into(), info)?;
        let selected = project.add_sound(music, SoundRole::Music, S)?;
        project.add_sound(voice, SoundRole::Voice, 2 * S)?;
        project.add_sound(fx, SoundRole::Effect, 3 * S)?;
        project.sounds[0].gain = 0.125;
        project.sounds[1].gain = 0.75;
        let narration = &mut project.sounds[1];
        narration.audio_fade = AudioFade::for_range(narration.range, 2 * S, S)?;
        Ok((project, selected))
    }

    #[test]
    fn the_two_variants_share_a_bounded_passage_and_preserve_other_audio() -> Result<()> {
        let (project, selected) = tutorial_project()?;
        let audition = Audition::new(&project, selected, 3 * S, Some(0.25))?;
        assert_eq!(audition.passage, Span { start: 3 * S, end: 8 * S });
        let mut expected = audition.variant(Choice::Original)?;
        assert_eq!(expected.duration(), 5 * S);
        assert_eq!(expected.sounds[1].gain, 0.75);
        assert_eq!(expected.sounds[1].range.start, S);
        assert_eq!(expected.sounds[1].audio_fade, project.sounds[1].audio_fade);
        assert_eq!(expected.sounds[2].role, SoundRole::Effect);
        assert_eq!(expected.sounds[0].gain, 0.125);
        expected.sounds[0].gain = 0.25;
        assert!(audition.variant(Choice::Alternate)? == expected);

        let near_end = Audition::new(&project, selected, 12 * S, Some(0.25))?;
        assert_eq!(near_end.passage, Span { start: 6 * S, end: 11 * S });
        Ok(())
    }

    #[test]
    fn passage_label_shows_milliseconds_without_changing_exact_ticks() -> Result<()> {
        let (project, selected) = tutorial_project()?;
        let start = 3 * S + 2_345;
        let audition = Audition::new(&project, selected, start, None)?;
        assert_eq!(audition.passage_label(), "Loop 00:03.000 to 00:08.000");
        assert_eq!(audition.passage, Span { start, end: start + 5 * S });
        assert_eq!(audition.excerpt.sounds[0].range.start, start - S);
        Ok(())
    }

    #[test]
    fn project_command_uses_the_only_music_or_asks_which_occurrence() -> Result<()> {
        let (mut project, first) = tutorial_project()?;
        let mut editor = Workbench::default();
        let mut voice_and_effects = project.clone();
        voice_and_effects.sounds.retain(|sound| sound.role != SoundRole::Music);
        editor.open_in_workbench(voice_and_effects, None, false);
        editor.open_music_audition()?;
        assert!(editor.music_audition.is_none());

        editor.open_in_workbench(project.clone(), None, false);
        editor.playhead = 3 * S;
        editor.open_music_audition()?;
        let Some(MusicAudition::Compare(audition)) = &editor.music_audition else {
            panic!("one Music occurrence should open the comparison");
        };
        assert_eq!(audition.sound, first);
        assert!(editor.selected.is_none());

        let second = project.add_sound(project.sounds[0].asset, SoundRole::Music, 4 * S)?;
        let voice = project.sounds[1].id;
        editor.open_in_workbench(project, None, false);
        editor.selected = Some(Selection::Sound(first));
        editor.playhead = 3 * S;
        editor.open_music_audition()?;
        assert!(matches!(editor.music_audition, Some(MusicAudition::ChooseOccurrence)));
        editor.selected = Some(Selection::Sound(voice));
        editor.begin_project_music_audition(second)?;
        let Some(MusicAudition::Compare(audition)) = &editor.music_audition else {
            panic!("the chosen Music occurrence should open the comparison");
        };
        assert_eq!(audition.sound, second);
        assert_eq!(audition.passage.start, 4 * S);
        assert_eq!(editor.playhead, 3 * S);
        assert!(editor.selected == Some(Selection::Sound(voice)));
        Ok(())
    }

    #[test]
    fn cancel_keeps_the_project_history_playhead_and_export_receipt() -> Result<()> {
        let (project, selected) = tutorial_project()?;
        let mut editor = Workbench::default();
        editor.open_in_workbench(project.clone(), None, false);
        editor.selected = Some(Selection::Sound(selected));
        editor.playhead = 3 * S;
        editor.export.qa_saved(PathBuf::from("previous export.mp4"));
        editor.begin_music_audition(selected, Some(0.25))?;
        let Some(MusicAudition::Compare(audition)) = &mut editor.music_audition else {
            panic!("comparison should be open");
        };
        audition.listening = Choice::Alternate;
        editor.finish_music_audition(&egui::Context::default(), None);
        assert!(editor.music_audition.is_none());
        assert!(editor.history.project == project);
        assert!(!editor.history.can_undo());
        assert!(!editor.dirty());
        assert_eq!(editor.playhead, 3 * S);
        assert!(editor.selected == Some(Selection::Sound(selected)));
        assert!(matches!(editor.export.status(), Some(preview::ExportStatus::Saved(_))));
        Ok(())
    }

    #[test]
    fn explicit_decisions_ignore_the_last_preview_and_alternate_is_one_edit() -> Result<()> {
        let (project, selected) = tutorial_project()?;
        let mut editor = Workbench::default();
        let ctx = egui::Context::default();
        editor.open_in_workbench(project.clone(), None, false);
        editor.selected = Some(Selection::Sound(selected));
        editor.playhead = 3 * S;
        editor.begin_music_audition(selected, Some(0.25))?;
        let Some(MusicAudition::Compare(audition)) = &mut editor.music_audition else {
            panic!("comparison should be open");
        };
        audition.listening = Choice::Alternate;
        editor.finish_music_audition(&ctx, Some(Choice::Original));
        assert!(editor.history.project == project);
        assert!(!editor.history.can_undo(), "keeping Original is a no-op");

        editor.begin_music_audition(selected, Some(0.25))?;
        editor.finish_music_audition(&ctx, Some(Choice::Alternate));
        let mut expected = project.clone();
        expected.sounds[0].gain = 0.25;
        assert!(editor.history.project == expected);
        assert_eq!(editor.playhead, 3 * S);
        assert!(editor.dirty());

        let folder = tempfile::tempdir()?;
        let path = folder.path().join("audition result.cvproj");
        editor.history.project.save(&path)?;
        assert_eq!(Project::load(&path)?.sounds, expected.sounds);

        editor.undo(&ctx);
        assert!(editor.history.project == project);
        assert!(!editor.history.can_undo(), "Use Alternate should add one history entry");
        Ok(())
    }
}
