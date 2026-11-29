//! Repeated A/B listening over a private preview of the selected music occurrence.
use super::{precise_clock, preview, Workbench};
use crate::{native_player::{EditorSegment, NativePlayer}, theme};
use anyhow::{ensure, Context as _, Result};
use cv_core::editor::{Id, Project, SoundRole, Span, TICKS_PER_SECOND};
use eframe::egui::{self, RichText};
use std::{sync::Arc, time::Duration};

const PASSAGE_LENGTH: u64 = 5 * TICKS_PER_SECOND;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Original,
    Alternate,
}

pub(super) struct Audition {
    sound: Id,
    passage: Span,
    excerpt: Project,
    original_gain: f64,
    alternate_gain: f64,
    choice: Choice,
    original: Option<Arc<EditorSegment>>,
    alternate: Option<Arc<EditorSegment>>,
    task: Option<preview::Worker<Arc<EditorSegment>>>,
    player: Option<NativePlayer>,
    playing: bool,
    error: Option<String>,
}

impl Audition {
    fn new(project: &Project, sound: Id, at: u64, draft_gain: f64) -> Result<Self> {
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
        let alternate_gain = if draft_gain != original_gain {
            draft_gain
        } else if original_gain > 0.0 {
            original_gain / 2.0
        } else {
            0.125
        };
        Ok(Self {
            sound, passage, excerpt, original_gain, alternate_gain, choice: Choice::Original,
            original: None, alternate: None, task: None, player: None, playing: false, error: None,
        })
    }

    fn gain(&self) -> f64 {
        match self.choice {
            Choice::Original => self.original_gain,
            Choice::Alternate => self.alternate_gain,
        }
    }

    fn variant(&self) -> Result<Project> {
        let mut project = self.excerpt.clone();
        let music = project.sounds.iter_mut().find(|clip| clip.id == self.sound)
            .context("The passage does not contain the selected music.")?;
        music.gain = self.gain();
        Ok(project)
    }

    fn play(&mut self, ctx: &egui::Context, choice: Choice) {
        if self.task.is_some() { return; }
        self.choice = choice;
        self.error = None;
        let cached = match choice {
            Choice::Original => &self.original,
            Choice::Alternate => &self.alternate,
        };
        if let Some(segment) = cached.clone() {
            self.play_segment(ctx, segment);
        } else {
            self.stop();
            match self.variant().and_then(|project| preview::render_audition(ctx, project)) {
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
                    match self.choice {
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
            if self.choice == Choice::Alternate { self.stop(); }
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

impl Workbench {
    pub(super) fn begin_music_audition(&mut self, sound: Id, draft_gain: f64) -> Result<()> {
        let audition = Audition::new(&self.history.project, sound, self.playhead, draft_gain)?;
        self.pause();
        self.music_audition = Some(audition);
        Ok(())
    }

    pub(super) fn music_audition_prompt(&mut self, ctx: &egui::Context) {
        let Some(audition) = &mut self.music_audition else { return; };
        audition.poll(ctx);
        let mut apply = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("editor-music-audition")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 36.0).clamp(180.0, 340.0));
            ui.heading("Compare Music Gain");
            ui.label(format!("Loop {} to {}", precise_clock(audition.passage.start), precise_clock(audition.passage.end)));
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
                ui.label(match audition.choice { Choice::Original => "Original · Looping", Choice::Alternate => "Alternate · Looping" });
            } else {
                ui.label("Choose a gain to hear the passage.");
            }
            ui.horizontal_wrapped(|ui| {
                let apply_label = match audition.choice { Choice::Original => "Apply Original", Choice::Alternate => "Apply Alternate" };
                apply = ui.add_enabled(audition.task.is_none(), egui::Button::new(apply_label)).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if apply || cancel || modal.should_close() {
            self.finish_music_audition(ctx, apply);
        }
    }

    fn finish_music_audition(&mut self, ctx: &egui::Context, apply: bool) {
        let Some(audition) = self.music_audition.take() else { return; };
        let (id, gain, original) = (audition.sound, audition.gain(), audition.original_gain);
        drop(audition);
        if !apply || gain == original { return; }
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
        let mut audition = Audition::new(&project, selected, 3 * S, 0.25)?;
        assert_eq!(audition.passage, Span { start: 3 * S, end: 8 * S });
        let mut expected = audition.variant()?;
        assert_eq!(expected.duration(), 5 * S);
        assert_eq!(expected.sounds[1].gain, 0.75);
        assert_eq!(expected.sounds[1].range.start, S);
        assert_eq!(expected.sounds[1].audio_fade, project.sounds[1].audio_fade);
        assert_eq!(expected.sounds[2].role, SoundRole::Effect);
        assert_eq!(expected.sounds[0].gain, 0.125);
        audition.choice = Choice::Alternate;
        expected.sounds[0].gain = 0.25;
        assert!(audition.variant()? == expected);

        let near_end = Audition::new(&project, selected, 12 * S, 0.25)?;
        assert_eq!(near_end.passage, Span { start: 6 * S, end: 11 * S });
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
        editor.begin_music_audition(selected, 0.25)?;
        editor.music_audition.as_mut().unwrap().choice = Choice::Alternate;
        editor.finish_music_audition(&egui::Context::default(), false);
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
    fn applying_the_alternate_is_a_single_persistent_gain_edit() -> Result<()> {
        let (project, selected) = tutorial_project()?;
        let mut editor = Workbench::default();
        let ctx = egui::Context::default();
        editor.open_in_workbench(project.clone(), None, false);
        editor.selected = Some(Selection::Sound(selected));
        editor.playhead = 3 * S;
        editor.begin_music_audition(selected, 0.25)?;
        editor.finish_music_audition(&ctx, true);
        assert!(!editor.history.can_undo(), "keeping Original is a no-op");

        editor.begin_music_audition(selected, 0.25)?;
        editor.music_audition.as_mut().unwrap().choice = Choice::Alternate;
        editor.finish_music_audition(&ctx, true);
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
        assert!(!editor.history.can_undo(), "Apply should add one history entry");
        Ok(())
    }
}
