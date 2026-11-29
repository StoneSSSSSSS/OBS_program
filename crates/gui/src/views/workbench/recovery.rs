//! Keep one editable recovery copy in the GUI's private profile.
use anyhow::{anyhow, Result};
use cv_core::editor::Project;
use eframe::egui;
use std::{
    io::ErrorKind,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

const SAVE_DELAY: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(30);

pub(super) struct Recovery {
    path: PathBuf,
    awaiting_choice: bool,
    owns_copy: bool,
    due: Option<Instant>,
    writer: Option<Receiver<Result<()>>>,
}

impl Recovery {
    pub(super) fn new(profile: PathBuf) -> Self {
        let path = profile.join("editor-recovery.cvproj");
        Self { awaiting_choice: path.exists(), path, owns_copy: false, due: None, writer: None }
    }

    pub(super) fn check_user_destination(&self, destination: &std::path::Path) -> Result<()> {
        let key = cv_core::paths::media_path_key;
        anyhow::ensure!(key(destination)? != key(&self.path)?,
            "This filename is reserved for editor recovery. Choose another name.");
        Ok(())
    }

    pub(super) fn awaiting_choice(&self) -> bool { self.awaiting_choice }

    pub(super) fn restore(&mut self) -> Result<Project> {
        let project = Project::load(&self.path)?;
        self.awaiting_choice = false;
        self.owns_copy = true;
        Ok(project)
    }

    pub(super) fn edited(&mut self, ctx: &egui::Context) {
        if !self.awaiting_choice && self.due.is_none() {
            self.due = Some(Instant::now() + SAVE_DELAY);
            ctx.request_repaint_after(SAVE_DELAY);
        }
    }

    fn finish_write(&mut self) -> Result<()> {
        if let Some(writer) = self.writer.take() {
            writer.recv().map_err(|_| anyhow!("Editor recovery worker stopped."))??;
            self.owns_copy = true;
        }
        Ok(())
    }

    pub(super) fn poll(&mut self, project: &Project, ctx: &egui::Context) -> Result<()> {
        if let Some(writer) = &self.writer {
            let result = match writer.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err(anyhow!("Editor recovery worker stopped.")),
            };
            self.writer = None;
            if let Err(error) = result {
                self.due = Some(Instant::now() + RETRY_DELAY);
                ctx.request_repaint_after(RETRY_DELAY);
                return Err(error);
            }
            self.owns_copy = true;
        }
        let Some(due) = self.due else { return Ok(()); };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return Ok(());
        }
        let project = project.clone();
        let path = self.path.clone();
        let wake = ctx.clone();
        let (tx, rx) = mpsc::channel();
        if let Err(error) = thread::Builder::new().name("clipvault-editor-recovery".into()).spawn(move || {
            let _ = tx.send(project.save(&path));
            wake.request_repaint();
        }) {
            self.due = Some(now + RETRY_DELAY);
            ctx.request_repaint_after(RETRY_DELAY);
            return Err(error.into());
        }
        self.writer = Some(rx);
        self.due = None;
        Ok(())
    }

    // A save, discard or undo to the saved state must win over an in-flight write.
    pub(super) fn clear(&mut self) -> Result<()> {
        self.due = None;
        let result = self.finish_write();
        if self.owns_copy || self.awaiting_choice {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.owns_copy = false;
        self.awaiting_choice = false;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_core::editor::TICKS_PER_SECOND;

    #[test]
    fn recover_and_save_a_copy_preserve_the_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().to_owned();
        let original = root.join("Original.cvproj");
        let mut project = Project::default();
        project.title("Original".into(), TICKS_PER_SECOND)?;
        project.save(&original)?;
        let bytes = std::fs::read(&original)?;
        project.color([22; 3], TICKS_PER_SECOND)?;
        let ctx = egui::Context::default();
        let mut first = Recovery::new(root.clone());
        assert!(first.check_user_destination(&first.path).is_err());
        first.check_user_destination(&original)?;
        first.edited(&ctx);
        first.due = Some(Instant::now());
        first.poll(&project, &ctx)?;
        first.finish_write()?;
        drop(first);

        let mut resumed = Recovery::new(root.clone());
        assert!(resumed.awaiting_choice());
        resumed.edited(&ctx);
        assert!(resumed.due.is_none());
        assert_eq!(resumed.restore()?, project);
        assert!(Recovery::new(root.clone()).awaiting_choice());
        project.save(&root.join("Recovered.cvproj"))?;
        resumed.clear()?;
        assert!(!Recovery::new(root).awaiting_choice());
        assert_eq!(std::fs::read(original)?, bytes);
        Ok(())
    }

    #[test]
    fn saving_or_discarding_during_a_write_cannot_resurrect_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut recovery = Recovery::new(dir.path().to_owned());
        let ctx = egui::Context::default();
        recovery.edited(&ctx);
        recovery.due = Some(Instant::now());
        recovery.poll(&Project::default(), &ctx)?;
        assert!(recovery.writer.is_some());
        recovery.clear()?;
        recovery.poll(&Project::default(), &ctx)?;
        assert!(!recovery.path.exists());
        assert!(recovery.writer.is_none() && recovery.due.is_none());
        Ok(())
    }
}
