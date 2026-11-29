use super::{filename, safe_name, PROJECT_EXTENSION};
use crate::{qa_driver, theme};
use anyhow::Result;
use cv_core::editor::{CollectionDestinationOccupied, Project};
use eframe::egui::{self, Ui};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

enum Status {
    Running(Receiver<Result<PathBuf>>),
    Saved(PathBuf),
    Occupied(PathBuf),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Collection {
    status: Option<Status>,
}

impl Collection {
    pub(super) fn has_status(&self) -> bool { self.status.is_some() }

    pub(super) fn has_conflict(&self) -> bool {
        matches!(self.status, Some(Status::Occupied(_)))
    }

    pub(super) fn running(&self) -> bool {
        matches!(self.status, Some(Status::Running(_)))
    }

    pub(super) fn clear_result(&mut self) {
        if !self.running() {
            self.status = None;
        }
    }

    pub(super) fn pick(
        &mut self,
        frame: &eframe::Frame,
        ctx: &egui::Context,
        current: Option<&Path>,
        project: &Project,
    ) {
        let directory = cv_core::paths::data_dir();
        let parent = match &self.status {
            Some(Status::Occupied(path)) => path.parent(),
            _ => None,
        }.or_else(|| current.and_then(Path::parent)).unwrap_or(&directory);
        let project_file = current.and_then(Path::file_name).map(OsString::from)
            .unwrap_or_else(|| format!("ClipVault - {}.{PROJECT_EXTENSION}", safe_name(&project.name)).into());
        let Some(destination) = qa_driver::save_file(|| {
            rfd::FileDialog::new()
                .set_parent(frame)
                .set_title("Collect Portable Project — Name a New Folder")
                .set_directory(parent)
                .set_file_name(format!("Portable - {}", safe_name(&project.name)))
                .save_file()
        }) else {
            return;
        };

        let (send, receive) = mpsc::channel();
        let wake = ctx.clone();
        let snapshot = project.clone();
        let task = std::thread::Builder::new().name("clipvault-editor-collect".into()).spawn(move || {
            let _ = send.send(snapshot.collect_portable(&destination, &project_file));
            wake.request_repaint();
        });
        self.status = Some(match task {
            Ok(_) => Status::Running(receive),
            Err(error) => Status::Failed(format!("Could not start collection: {error}")),
        });
    }

    pub(super) fn poll(&mut self) {
        let Some(Status::Running(receive)) = &self.status else { return; };
        self.status = Some(match receive.try_recv() {
            Ok(Ok(path)) => Status::Saved(path),
            Ok(Err(error)) => match error.downcast::<CollectionDestinationOccupied>() {
                Ok(occupied) => Status::Occupied(occupied.path),
                Err(error) => Status::Failed(format!("Could not collect portable project: {error:#}")),
            },
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Status::Failed("Portable project worker stopped. Try again.".into()),
        });
    }

    pub(super) fn show(&mut self, ui: &mut Ui, error_details: &mut Option<String>, can_retry: bool) -> bool {
        let Some(status) = &self.status else { return false; };
        let mut dismiss = false;
        let mut retry = false;
        ui.horizontal(|ui| match status {
            Status::Running(_) => {
                ui.spinner();
                ui.label("Collecting portable project…");
            }
            Status::Saved(path) => {
                dismiss = ui.small_button("Dismiss").on_hover_text("Hide the collection result").clicked();
                if let Some(folder) = path.parent() {
                    if ui.small_button("Open Handoff Folder").on_hover_text(folder.display().to_string()).clicked() {
                        if let Err(error) = std::process::Command::new("explorer.exe").arg(folder).spawn() {
                            *error_details = Some(format!("Open {}: {error}", folder.display()));
                        }
                    }
                }
                let label = format!("Collected {}. Original project and media untouched.", filename(path));
                ui.add(egui::Label::new(label).truncate()).on_hover_text(path.display().to_string());
            }
            Status::Occupied(path) => {
                retry = ui.add_enabled(can_retry, egui::Button::new("Choose New Folder…").small()).clicked();
                if ui.small_button("Details").clicked() {
                    *error_details = Some(format!("A file or folder already exists at {}. Choose a new folder name.", path.display()));
                }
                dismiss = ui.small_button("Dismiss").on_hover_text("Hide the collection error").clicked();
                let label = format!("“{}” already exists", filename(path));
                ui.add(egui::Label::new(egui::RichText::new(label).color(theme::DANGER)).truncate())
                    .on_hover_text(path.display().to_string());
            }
            Status::Failed(error) => {
                dismiss = ui.small_button("Dismiss").on_hover_text("Hide the collection error").clicked();
                if ui.small_button("Details").clicked() {
                    *error_details = Some(error.clone());
                }
                let label = egui::Label::new(egui::RichText::new(error).color(theme::DANGER)).truncate();
                ui.add(label).on_hover_text(error);
            }
        });
        if dismiss {
            self.status = None;
        }
        retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupied_destination_is_a_retryable_status_with_the_path() {
        let path = PathBuf::from("long/parent/Existing handoff");
        let (sender, receiver) = mpsc::channel();
        let mut collection = Collection { status: Some(Status::Running(receiver)) };
        sender.send(Err(CollectionDestinationOccupied { path: path.clone() }.into())).unwrap();
        collection.poll();
        assert!(matches!(&collection.status, Some(Status::Occupied(occupied)) if occupied == &path));
        assert!(!collection.running());
        collection.clear_result();
        assert!(!collection.has_status());
    }

    #[test]
    fn changing_projects_clears_the_previous_receipt_and_keeps_a_copy_in_progress() {
        let mut collection = Collection { status: Some(Status::Saved(PathBuf::from("old/Handoff.cvproj"))) };
        collection.clear_result();
        assert!(collection.status.is_none());
        collection.status = Some(Status::Failed("occupied folder".into()));
        collection.clear_result();
        assert!(collection.status.is_none());

        let (sender, receiver) = mpsc::channel();
        collection.status = Some(Status::Running(receiver));
        collection.clear_result();
        assert!(collection.running());
        let path = PathBuf::from("new/Handoff.cvproj");
        sender.send(Ok(path.clone())).unwrap();
        collection.poll();
        assert!(matches!(&collection.status, Some(Status::Saved(saved)) if saved == &path));
    }
}
