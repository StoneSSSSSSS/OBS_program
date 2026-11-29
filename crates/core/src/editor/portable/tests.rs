use super::*;
use crate::editor::{AssetInfo, AssetKind, TICKS_PER_SECOND};
use std::path::Component;

const NAME: &str = "Festival.cvproj";
const VIDEO: AssetInfo = AssetInfo {
    kind: AssetKind::Video,
    fps_milli: Some(25_000),
    duration: 4 * TICKS_PER_SECOND,
    width: 320,
    height: 192,
};
const AUDIO: AssetInfo = AssetInfo {
    kind: AssetKind::Audio,
    fps_milli: None,
    duration: 4 * TICKS_PER_SECOND,
    width: 0,
    height: 0,
};

#[test]
fn collects_current_edit_and_every_bin_source_without_touching_donor() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let donor = tmp.path().join("Donor");
    fs::create_dir_all(donor.join("Wide"))?;
    fs::create_dir_all(donor.join("Replay"))?;
    let wide = donor.join("Wide").join("Court.mp4");
    let replay = donor.join("Replay").join("Court.mp4");
    let unused_audio = donor.join("Unused.wav");
    fs::write(&wide, b"wide camera bytes")?;
    fs::write(&replay, b"replay camera bytes")?;
    fs::write(&unused_audio, b"unused media bin item")?;

    let mut project = Project::default();
    let wide_id = project.import(wide.clone(), VIDEO)?;
    let replay_id = project.import(replay.clone(), VIDEO)?;
    project.import(unused_audio.clone(), AUDIO)?;
    let repeated_id = project.import(donor.join("Prior wide.mp4"), VIDEO)?;
    project.relink(repeated_id, wide.clone(), VIDEO)?;
    project.append(wide_id)?;
    project.append(replay_id)?;
    let donor_path = donor.join(NAME);
    project.save(&donor_path)?;
    let donor_bytes = fs::read(&donor_path)?;

    let mut editing = Project::load(&donor_path)?;
    editing.name = "Unsaved festival revision".into();
    editing.append(wide_id)?;
    editing.append(repeated_id)?;
    let package = tmp.path().join("Package");
    assert_eq!(editing.clone().collect_portable(&package, OsStr::new(NAME))?, package.join(NAME));
    assert_eq!(fs::read(&donor_path)?, donor_bytes);
    assert_eq!(fs::read(&wide)?, b"wide camera bytes");
    assert_eq!(fs::read(&replay)?, b"replay camera bytes");
    assert_eq!(fs::read(&unused_audio)?, b"unused media bin item");
    assert_eq!(fs::read_dir(package.join("Media"))?.count(), 3);

    let moved = tmp.path().join("Recipient moved the package");
    fs::rename(&package, &moved)?;
    fs::rename(&donor, tmp.path().join("Donor no longer available at original path"))?;
    let moved_project = moved.join(NAME);
    let stored: Project = serde_json::from_reader(File::open(&moved_project)?)?;
    for asset in &stored.assets {
        assert!(asset.path.starts_with("Media"));
        assert!(asset.path.components().all(|part| matches!(part, Component::Normal(_))));
    }
    assert_eq!(stored.assets[0].path, stored.assets[3].path);
    assert_ne!(stored.assets[0].path, stored.assets[1].path);
    assert_eq!(stored.assets[0].path.file_name(), stored.assets[1].path.file_name());
    let mut reopened = Project::load(&moved_project)?;
    for (asset, expected) in reopened.assets.iter().zip([
        b"wide camera bytes".as_slice(),
        b"replay camera bytes".as_slice(),
        b"unused media bin item".as_slice(),
        b"wide camera bytes".as_slice(),
    ]) {
        assert!(asset.path.starts_with(&moved));
        assert_eq!(fs::read(&asset.path)?, expected);
    }
    for (asset, original) in reopened.assets.iter_mut().zip(&editing.assets) {
        asset.path.clone_from(&original.path);
    }
    assert_eq!(reopened, editing);
    Ok(())
}

#[test]
fn rejects_missing_even_for_unused_bin_media_and_allows_retry() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let missing = tmp.path().join("Missing replay.mp4");
    let target = tmp.path().join("Package");
    let mut project = Project::default();
    project.import(missing.clone(), VIDEO)?;

    let error = project.clone().collect_portable(&target, OsStr::new(NAME)).unwrap_err();
    let details = format!("{error:#}");
    assert!(details.contains("Missing replay.mp4") && details.contains("Relink Media"), "{details}");
    assert_eq!(fs::read_dir(tmp.path())?.count(), 0);
    fs::write(&missing, b"restored source")?;
    let path = project.collect_portable(&target, OsStr::new(NAME))?;
    assert!(path.is_file());
    Ok(())
}

#[test]
fn rolls_back_a_late_copy_failure_without_publishing_or_leaving_staging() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let wide = tmp.path().join("Wide.mp4");
    let replay = tmp.path().join("Locked replay.mp4");
    fs::write(&wide, b"wide camera bytes")?;
    fs::write(&replay, b"replay camera bytes")?;
    let lock = File::options().write(true).open(&replay)?;
    let target = tmp.path().join("Package");
    let mut project = Project::default();
    project.import(wide, VIDEO)?;
    project.import(replay, VIDEO)?;

    let error = project.clone().collect_portable(&target, OsStr::new(NAME)).unwrap_err();
    assert!(format!("{error:#}").contains("Locked replay.mp4"));
    assert_eq!(fs::read_dir(tmp.path())?.count(), 2);
    drop(lock);
    assert!(project.collect_portable(&target, OsStr::new(NAME))?.is_file());
    Ok(())
}

#[test]
fn leaves_existing_destination_files_and_folders_intact() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("Existing file");
    fs::write(&file, b"keep this file")?;
    let folder = tmp.path().join("Existing folder");
    fs::create_dir(&folder)?;
    fs::write(folder.join("keep.txt"), b"keep this folder")?;
    for destination in [&file, &folder] {
        let error = Project::default().collect_portable(destination, OsStr::new(NAME)).unwrap_err();
        let occupied = error.downcast_ref::<CollectionDestinationOccupied>().expect("typed collision");
        assert_eq!(&occupied.path, destination);
    }
    assert_eq!(fs::read(&file)?, b"keep this file");
    assert_eq!(fs::read(folder.join("keep.txt"))?, b"keep this folder");
    assert_eq!(fs::read_dir(tmp.path())?.count(), 2);
    Ok(())
}

#[test]
fn publication_cannot_replace_a_folder_created_after_staging() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let destination = tmp.path().join("Package");
    let staging = tempfile::tempdir_in(tmp.path())?;
    let staging_path = staging.path().to_owned();
    fs::write(staging.path().join(NAME), b"staged project")?;
    fs::create_dir(&destination)?;

    let error = publish(staging, &destination).unwrap_err();
    let occupied = error.downcast_ref::<CollectionDestinationOccupied>().expect("typed late collision");
    assert_eq!(occupied.path, destination);
    assert_eq!(fs::read_dir(&destination)?.count(), 0);
    assert!(!staging_path.exists());
    Ok(())
}
