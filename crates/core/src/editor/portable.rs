use super::Project;
use anyhow::{ensure, Context, Result};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use windows::{
    core::{HSTRING, PCWSTR},
    Win32::Storage::FileSystem::{MoveFileW, FILE_SHARE_READ},
};

#[derive(Debug, thiserror::Error)]
#[error("A file or folder already exists at {}. Choose a new folder name.", .path.display())]
pub struct CollectionDestinationOccupied {
    pub path: PathBuf,
}

impl Project {
    /// Publish a copy of this edit and its Media Bin into a new folder.
    pub fn collect_portable(mut self, destination: &Path, project_filename: &OsStr) -> Result<PathBuf> {
        self.validate()?;
        let project_name = Path::new(project_filename);
        ensure!(project_name.file_name() == Some(project_filename), "Choose a project filename.");
        let destination = std::path::absolute(destination)?;
        let folder_name = destination.file_name().context("Choose a name for a new handoff folder.")?;
        let parent = destination.parent().context("Choose a location for the new handoff folder.")?;
        let parent = fs::canonicalize(parent).with_context(|| format!("Open the parent folder {}", parent.display()))?;
        let target = parent.join(folder_name);
        require_new_destination(&destination)?;

        let sources = self.assets.iter().map(|asset| {
            fs::canonicalize(&asset.path).with_context(|| unavailable(&asset.path))
        }).collect::<Result<Vec<_>>>()?;
        let staging = tempfile::Builder::new()
            .prefix(".clipvault-collect-")
            .tempdir_in(&parent)
            .with_context(|| format!("Prepare the new folder at {}", parent.display()))?;
        let media = staging.path().join("Media");
        fs::create_dir(&media)?;
        let mut copies = HashMap::new();
        for (asset, source) in self.assets.iter_mut().zip(sources) {
            let next_folder = copies.len() + 1;
            let copy = match copies.entry(source) {
                std::collections::hash_map::Entry::Occupied(existing) => existing.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let name = asset.path.file_name().context("The media has no filename.")?;
                    // Keep each original basename even when two sources have the same name.
                    let source_folder = media.join(next_folder.to_string());
                    fs::create_dir(&source_folder)?;
                    let copy = source_folder.join(name);
                    copy_media(entry.key(), &copy).with_context(|| format!("Collect {}", asset.path.display()))?;
                    entry.insert(copy)
                }
            };
            asset.path = copy.clone();
        }
        self.save(&staging.path().join(project_name))?;
        publish(staging, &target)?;
        Ok(destination.join(project_name))
    }
}

fn unavailable(path: &Path) -> String {
    format!("Source unavailable: {}. Locate it with Relink Media in the Media Bin and try again.", path.display())
}

fn copy_media(source: &Path, destination: &Path) -> Result<()> {
    // Copy through a read-only handle that denies concurrent writes and deletion
    // so a source cannot change while it is being collected.
    let mut input = File::options().read(true).share_mode(FILE_SHARE_READ.0).open(source)
        .with_context(|| unavailable(source))?;
    ensure!(input.metadata()?.is_file(), "{}", unavailable(source));
    let mut output = File::create_new(destination)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    Ok(())
}

fn require_new_destination(destination: &Path) -> Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(CollectionDestinationOccupied { path: destination.to_owned() }.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Check {}", destination.display())),
    }
}

fn publish(staging: tempfile::TempDir, destination: &Path) -> Result<()> {
    let from = HSTRING::from(staging.path().as_os_str());
    let to = HSTRING::from(destination.as_os_str());
    // MoveFileW refuses an occupied target even when an empty directory appeared
    // during collection. std::fs::rename can replace that directory on Windows.
    // SAFETY: both HSTRINGs are NUL-terminated and live until the call returns.
    if let Err(error) = unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) } {
        require_new_destination(destination)?;
        return Err(error).with_context(|| format!("Finish the portable project at {}", destination.display()));
    }
    let _ = staging.keep();
    Ok(())
}

#[cfg(test)]
mod tests;
