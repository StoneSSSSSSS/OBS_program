//! Timeline cues are editorial bookmarks; they do not affect the render.

use super::{frame_number, frame_tick, last_frame, Project};
use anyhow::{ensure, Context, Result};

const MAX_CUES: usize = 512;

impl Project {
    pub fn cues(&self) -> &[u64] {
        &self.cues
    }

    /// Nearest visible project frame, including when the playhead is at End.
    pub fn cue_frame_tick(&self, at: u64) -> Option<u64> {
        let duration = self.duration();
        let fps = self.canvas.fps;
        let last = last_frame(duration, fps)?;
        Some(snap(at.min(duration), fps, last))
    }

    /// Stored time and current project-frame time for each cue inside the movie.
    /// Several saved times can appear on the same frame after reducing the rate.
    pub fn cue_frames(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let duration = self.duration();
        let fps = self.canvas.fps;
        let last = last_frame(duration, fps);
        self.cues.iter().copied().take_while(move |tick| *tick < duration)
            .filter_map(move |tick| last.map(|last| (tick, snap(tick, fps, last))))
    }

    pub fn add_cue(&mut self, at: u64) -> Result<u64> {
        let at = self.cue_frame_tick(at).context("Add media before placing a cue.")?;
        if self.cue_frames().any(|(_, frame)| frame == at) {
            return Ok(at);
        }
        if let Err(index) = self.cues.binary_search(&at) {
            ensure!(self.cues.len() < MAX_CUES, "This project already has {MAX_CUES} cues.");
            self.cues.insert(index, at);
        }
        Ok(at)
    }

    pub fn remove_cue(&mut self, tick: u64) -> Result<()> {
        let index = self.cues.binary_search(&tick).ok().context("This cue no longer exists.")?;
        self.cues.remove(index);
        Ok(())
    }

    pub(super) fn validate_cues(&self) -> Result<()> {
        ensure!(self.cues.len() <= MAX_CUES, "This project has more than {MAX_CUES} cues.");
        ensure!(self.cues.windows(2).all(|pair| pair[0] < pair[1])
            && self.cues.last().is_none_or(|tick| *tick <= i64::MAX as u64),
            "The project contains invalid cue times.");
        Ok(())
    }
}

fn snap(at: u64, fps: u32, last: u64) -> u64 {
    frame_tick(frame_number(at, fps).min(last), fps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{History, Span, TICKS_PER_SECOND};

    #[test]
    fn cues_snap_to_visible_frames_sort_and_participate_in_history() -> Result<()> {
        let mut project = Project::default();
        assert!(project.add_cue(0).is_err());
        project.canvas.fps = 24;
        project.color([10, 20, 30], 2 * TICKS_PER_SECOND)?;
        let mut history = History::new(project);
        let end = history.edit(|p| p.add_cue(u64::MAX))?;
        let beat = history.edit(|p| p.add_cue(TICKS_PER_SECOND / 2 + 10_000))?;
        assert_eq!(end, frame_tick(47, 24));
        assert_eq!(beat, TICKS_PER_SECOND / 2);
        assert_eq!(history.edit(|p| p.add_cue(beat))?, beat);
        assert_eq!(history.project.cues(), &[beat, end]);
        history.edit(|p| p.remove_cue(beat))?;
        assert_eq!(history.project.cues(), &[end]);
        assert!(history.undo());
        assert_eq!(history.project.cues(), &[beat, end]);
        assert!(history.redo());
        assert_eq!(history.project.cues(), &[end]);
        assert!(history.undo());
        assert!(history.undo());
        assert_eq!(history.project.cues(), &[end], "duplicate adds do not create history");
        Ok(())
    }

    #[test]
    fn lowering_fps_projects_distinct_cues_to_one_frame_without_merging_them() -> Result<()> {
        let mut project = Project::default();
        project.canvas.fps = 60;
        project.color([10; 3], 2 * TICKS_PER_SECOND)?;
        let a = project.add_cue(frame_tick(29, 60))?;
        let b = project.add_cue(frame_tick(30, 60))?;
        assert_ne!(a, b);

        project.canvas.fps = 24;
        let frame = frame_tick(12, 24);
        assert_eq!(project.cue_frames().collect::<Vec<_>>(), [(a, frame), (b, frame)]);
        assert_eq!(project.cue_frame_tick(a), Some(frame));
        assert_eq!(project.add_cue(frame)?, frame);
        assert_eq!(project.cues(), &[a, b], "changing the timebase preserves the original cues");

        project.canvas.fps = 60;
        assert_eq!(project.cue_frames().collect::<Vec<_>>(), [(a, a), (b, b)]);
        Ok(())
    }

    #[test]
    fn cues_round_trip_and_do_not_extend_a_trimmed_or_rendered_project() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cues.cvproj");
        let mut project = Project::default();
        project.color([6; 3], 4 * TICKS_PER_SECOND)?;
        let old_document = serde_json::to_value(&project)?;
        assert!(old_document.get("cues").is_none());
        assert!(serde_json::from_value::<Project>(old_document)?.cues().is_empty());
        let beat = project.add_cue(3 * TICKS_PER_SECOND)?;
        project.shots[0].range.end = 2 * TICKS_PER_SECOND;
        assert_eq!(project.duration(), 2 * TICKS_PER_SECOND);
        project.save(&path)?;
        let reopened = Project::load(&path)?;
        assert_eq!(reopened.cues(), &[beat]);
        assert_eq!(reopened.duration(), 2 * TICKS_PER_SECOND);
        assert!(reopened.slice(Span { start: 0, end: TICKS_PER_SECOND })?.cues().is_empty());
        Ok(())
    }
}
