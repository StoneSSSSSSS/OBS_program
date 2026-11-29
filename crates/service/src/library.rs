//! Library maintenance: index 24/7 recordings, enforce retention, scan the
//! clips folder, probe/thumbnail new files, and (once) tidy the folders the
//! old program created.

use crate::clips::{move_file, probe_and_thumb, remove_dir_if_empty};
use crate::shared::{media_path_allowed, require_media_path, LibCmd, Shared};
use cv_core::db::Db;
use cv_core::ipc::Event;
use cv_core::model::NewClip;
use cv_core::naming::{legacy_folder_to_game, merge_key, sanitize_component, unique_path};
use cv_core::filenames::{is_video_file, parse_timestamp_ms, parse_wall_time};
use cv_core::retention::{apply_deletions, Deletion, Policy, Reason, SegmentInfo};
use cv_core::util::{human_bytes, now_ms, system_time_ms};
use cv_media::probe::MediaInfo;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOLEAN, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, VOLUME_NAME_DOS,
};

pub const KEPT_DIR: &str = "Kept";
pub const EXPORTS_DIR: &str = "_Exports";
const META_LEGACY_REORG: &str = "legacy_reorg_v1";

pub fn run(sh: Arc<Shared>, rx: crossbeam_channel::Receiver<LibCmd>) {
    let db = match Db::open_default() {
        Ok(d) => d,
        Err(e) => {
            tracing::error!("library: cannot open database: {e:#}");
            return;
        }
    };
    if !cv_core::paths::uses_local_storage() && sh.cfg.read().validate_media_folders().is_ok() {
        if let Err(e) = legacy_reorganize(&sh, &db) {
            tracing::warn!("folder tidy-up failed: {e:#}");
        }
    }
    let mut last_clip_scan: Option<Instant> = None;
    let mut force_scan = true;
    loop {
        if sh.is_shutting_down() {
            break;
        }
        let rec_changed = index_recordings(&sh, &db);
        if rec_changed {
            sh.emit(Event::RecordingsChanged);
        }
        retention(&sh, &db);
        let scan_due = last_clip_scan.map(|t| t.elapsed() > Duration::from_secs(300)).unwrap_or(true);
        if force_scan || scan_due {
            if scan_clips(&sh, &db) {
                sh.emit(Event::LibraryChanged);
            }
            last_clip_scan = Some(Instant::now());
            force_scan = false;
        }
        probe_pending(&sh, &db);
        update_disk_status(&sh, &db);

        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(LibCmd::Rescan) => force_scan = true,
            Ok(LibCmd::RecordingsChanged) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        for cmd in rx.try_iter() {
            force_scan |= matches!(cmd, LibCmd::Rescan);
        }
    }
}

fn list_videos(dir: &Path) -> Vec<PathBuf> {
    if !media_path_allowed(dir) {
        return Vec::new();
    }
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            media_path_allowed(p) && p.is_file() && is_video_file(p)
                && !name.starts_with(".cv_")
        }).collect())
        .unwrap_or_default()
}

/// Sync the recordings table with the folder. Returns true if anything changed.
fn index_recordings(sh: &Shared, db: &Db) -> bool {
    let cfg = sh.cfg();
    if cfg.validate_media_folders().is_err() {
        return false;
    }
    let folder = PathBuf::from(&cfg.recording.folder);
    if !media_path_allowed(&folder) || !folder.is_dir() {
        return false;
    }
    let _lock = sh.library_lock.lock();
    let mut changed = false;
    let mut present: HashSet<String> = HashSet::new();
    let existing: HashMap<String, cv_core::model::Recording> =
        db.list_recordings().unwrap_or_default().into_iter().map(|r| (r.path.to_lowercase(), r)).collect();
    let now = now_ms();

    let mut files: Vec<(PathBuf, bool)> = list_videos(&folder).into_iter().map(|p| (p, false)).collect();
    files.extend(list_videos(&folder.join(KEPT_DIR)).into_iter().map(|p| (p, true)));
    for (p, kept) in files {
        let path = p.to_string_lossy().to_string();
        present.insert(path.to_lowercase());
        let meta = p.metadata().ok();
        let size = meta.as_ref().map(|m| m.len() as i64).unwrap_or(0);
        let prev = existing.get(&path.to_lowercase());
        let named_start = parse_timestamp_ms(&p);
        let start = prev.map(|r| r.start_ms).or(named_start)
            .or_else(|| meta.as_ref().and_then(|m| m.created().ok()).map(system_time_ms))
            .unwrap_or(now);
        let filetime = meta.as_ref().map(|m| std::os::windows::fs::MetadataExt::last_write_time(m) as i64);
        let is_live = sh.is_live(&path);
        let status = if is_live { "recording" } else { "complete" };
        let needs_upsert = prev.map(|r| r.size != size || r.status != status).unwrap_or(true);
        let id = if needs_upsert {
            changed = true;
            match db.upsert_recording(&path, start, size, status) {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!("index {path}: {e:#}");
                    continue;
                }
            }
        } else {
            prev.unwrap().id
        };
        if kept && !prev.map(|r| r.kept).unwrap_or(false) {
            let _ = db.set_recording_kept(id, true, &path);
            changed = true;
        }
        // Marked "keep" while it was still being written: move it now.
        if !kept && !is_live && prev.is_some_and(|r| r.kept) && !sh.recording_sources.contains(&p) {
            if let Ok(dest) = kept_destination(&p, &folder.join(KEPT_DIR)) {
                if move_file(&p, &dest, Duration::from_secs(5)).is_ok() {
                    let _ = db.set_recording_kept(id, true, &dest.to_string_lossy());
                    changed = true;
                    continue;
                }
            }
        }
        if is_live {
            let _ = db.set_recording_duration(id, ((now - start) as f64 / 1000.0).max(0.0));
        } else if prev.is_none_or(|r| !r.probed || r.size != size || r.probe_filetime != filetime || r.is_live()) {
            let info = cv_media::probe::probe(&p).ok().filter(|i| i.width > 0 && i.height > 0 && i.duration.is_finite() && i.duration > 0.0);
            let start = info.as_ref().and_then(|info| {
                archive_start_ms(&p, named_start, prev.map(|r| r.start_ms), info)
            }).unwrap_or(start);
            let (duration, tracks, valid) = info.map_or((0.0, 0, false), |i| (i.duration, i.audio.len() as i64, true));
            // Partial copies and locked files remain retryable. Filesystem age
            // is unrelated to the amount of playable media in an archive.
            if needs_upsert || prev.is_none_or(|r| r.start_ms != start || r.duration != duration || r.audio_tracks != tracks || r.probed != valid || r.probe_filetime != filetime) {
                changed |= db.set_recording_probe(id, start, duration, tracks, valid, filetime).is_ok();
            }
        }
    }
    // Forget files that are gone.
    for (k, r) in &existing {
        if Path::new(&r.path).starts_with(&folder) && !present.contains(k)
            && std::fs::metadata(&r.path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            let _ = db.delete_recording_by_path(&r.path);
            changed = true;
        }
    }
    changed
}

fn archive_start_ms(path: &Path, named_start: Option<i64>, indexed_start: Option<i64>, info: &MediaInfo) -> Option<i64> {
    let Some(anchor) = info.start_ms else { return named_start };
    let Some(named) = named_start else { return Some(anchor) };
    if let Some(captured) = info.capture_name.as_deref().and_then(|name| parse_wall_time(Path::new(name))) {
        // The displayed timestamp survives timezone moves, DST folds, and
        // filename suffixes. A different timestamp is an intentional placement.
        return Some(if parse_wall_time(path) == Some(captured) { anchor } else { named });
    }
    // Older native files have no capture name. Keep the absolute anchor if it
    // was already indexed, or if the name still agrees in the current zone.
    Some(if indexed_start == Some(anchor)
        || named.div_euclid(1000) == anchor.div_euclid(1000)
        || cv_media::recorder::segment_name(named) == cv_media::recorder::segment_name(anchor)
    {
        anchor
    } else {
        named
    })
}

fn retention(sh: &Shared, db: &Db) {
    let cfg = sh.cfg();
    if cfg.recording.rolling_seconds().is_some() || cfg.validate_media_folders().is_err() {
        return;
    }
    let folder = PathBuf::from(&cfg.recording.folder);
    if !media_path_allowed(&folder) {
        return;
    }
    let _lock = sh.library_lock.lock();
    let Ok(archive_dir) = folder.canonicalize() else { return };
    let archive = resolved_path_key(&archive_dir);
    let measure_free = || crate::win::shell::disk_space(&archive_dir).map(|(free, _)| free);
    let Some(free) = measure_free() else { return };
    let Ok(registered_clips) = db.clip_paths() else { return };
    let saved: HashSet<_> = registered_clips.iter().filter_map(|(_, path, _)| {
        cv_core::paths::media_path_key(Path::new(path)).ok()
    }).collect();
    let recs = db.list_recordings().unwrap_or_default();
    let segments: Vec<SegmentInfo> = recs
        .iter()
        .filter(|recording| recording.is_live() || (recording.probed && recording.duration > 0.0))
        .filter(|recording| retention_path_allowed(Path::new(&recording.path), &archive, &saved))
        .map(|r| SegmentInfo {
            path: PathBuf::from(&r.path),
            start_ms: r.start_ms,
            end_ms: if r.duration > 0.0 { r.end_ms() } else { r.start_ms },
            size: r.size.max(0) as u64,
            in_progress: r.is_live(),
            kept: r.kept,
        })
        .collect();
    let policy = Policy::from_config(&cfg.recording);
    let filetimes: HashMap<_, _> = recs.iter().filter_map(|r| {
        Some((Path::new(&r.path), r.probe_filetime?))
    }).collect();
    let mut catalog_changed = false;
    let removed = apply_deletions(&segments, now_ms(), free, policy, |segment, _| {
        let current = sh.cfg.read();
        if sh.is_shutting_down()
            || current.recording.rolling_seconds().is_some()
            || current.recording.folder != cfg.recording.folder
            || Policy::from_config(&current.recording) != policy
            || current.validate_media_folders().is_err()
        {
            return Deletion::Stop;
        }
        let path = &segment.path;
        if sh.is_live(&path.to_string_lossy()) || sh.recording_sources.contains(path)
            || !retention_path_allowed(path, &archive, &saved) {
            return Deletion::Skipped;
        }
        let Some(&filetime) = filetimes.get(path.as_path()) else { return Deletion::Skipped };
        match delete_archive_candidate(segment, filetime, &archive, &saved) {
            Ok(outcome) => {
                if matches!(outcome, Deletion::Removed | Deletion::Missing) {
                    catalog_changed |= db.delete_recording_by_path(&path.to_string_lossy()).is_ok();
                }
                outcome
            }
            Err(error) => {
                tracing::warn!("could not delete old recording {}: {error:#}", path.display());
                Deletion::Skipped
            }
        }
    }, measure_free);

    if !removed.is_empty() {
        let count = removed.len();
        let deleted = removed.iter().map(|(segment, _)| segment.size).sum();
        let why = if removed.iter().any(|(_, reason)| *reason == Reason::LowDisk) {
            "to keep free disk space"
        } else if removed.iter().any(|(_, reason)| *reason == Reason::TotalSize) {
            "to stay under the storage cap"
        } else {
            "older than the retention window"
        };
        sh.log_event("info", format!("Deleted {count} old recording(s), {} ({why})", human_bytes(deleted)));
    }
    if catalog_changed || !removed.is_empty() {
        sh.emit(Event::RecordingsChanged);
    }
}

fn retention_path_allowed(path: &Path, archive: &Path, saved: &HashSet<PathBuf>) -> bool {
    media_path_allowed(path) && cv_core::paths::media_path_key(path).is_ok_and(|key| key.starts_with(archive) && !saved.contains(&key))
}

fn delete_archive_candidate(
    segment: &SegmentInfo,
    filetime: i64,
    archive: &Path,
    saved: &HashSet<PathBuf>,
) -> anyhow::Result<Deletion> {
    let path = &segment.path;
    // Require a closed file and keep the same object through the media probe
    // and deletion. Retention must leave symlinks and other reparse points alone.
    let file = match OpenOptions::new()
        .access_mode(GENERIC_READ.0 | DELETE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Deletion::Missing),
        Err(error) => return Err(error.into()),
    };
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info)? };
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || info.nNumberOfLinks != 1 {
        return Ok(Deletion::Skipped);
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let modified = (i64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
        | i64::from(info.ftLastWriteTime.dwLowDateTime);
    if size != segment.size || modified != filetime {
        return Ok(Deletion::Skipped);
    }
    let key = opened_archive_path(handle)?;
    if key.parent() != Some(archive) || saved.contains(&key) {
        return Ok(Deletion::Skipped);
    }

    // Native recordings are fragmented and carry ClipVault start metadata.
    // Flat saved clips can carry the same metadata, and legacy recordings
    // can still be playable. Neither is disposable archive footage.
    let reader = match cv_media::mp4::reader::Mp4Reader::open_file(path, file.try_clone()?) {
        Ok(reader) => reader,
        Err(_) => return Ok(Deletion::Skipped),
    };
    if !reader.is_fragmented() || !cv_media::recorder::parse_meta(&reader.metas).iter().any(|meta| meta.start_ms.is_some()) {
        return Ok(Deletion::Skipped);
    }
    drop(reader);

    // A new hardlink can be created while the file is open. Check again
    // after reading the MP4, immediately before requesting disposition.
    unsafe { GetFileInformationByHandle(handle, &mut info)? };
    if info.nNumberOfLinks != 1 {
        return Ok(Deletion::Skipped);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: BOOLEAN(1) };
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )?;
    }
    drop(file);
    Ok(Deletion::Removed)
}

fn opened_archive_path(handle: HANDLE) -> std::io::Result<PathBuf> {
    let mut name = vec![0; 260];
    loop {
        let length = unsafe { GetFinalPathNameByHandleW(handle, &mut name, VOLUME_NAME_DOS) } as usize;
        if length == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if length < name.len() {
            let path = OsString::from_wide(&name[..length]);
            return Ok(resolved_path_key(Path::new(&path)));
        }
        name.resize(length + 1, 0);
    }
}

fn resolved_path_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Find clips added/removed outside the app. Returns true if anything changed.
fn scan_clips(sh: &Shared, db: &Db) -> bool {
    let cfg = sh.cfg();
    if cfg.validate_media_folders().is_err() {
        return false;
    }
    let root = PathBuf::from(&cfg.clips.folder);
    if !media_path_allowed(&root) {
        return false;
    }
    if !root.is_dir() {
        let _ = std::fs::create_dir_all(&root);
        if !root.is_dir() {
            return false; // drive missing: don't mark everything as missing
        }
    }
    let _lock = sh.library_lock.lock();
    let mut changed = false;
    let known: HashMap<String, (i64, bool)> =
        db.clip_paths().unwrap_or_default().into_iter().map(|(id, p, m)| (p.to_lowercase(), (id, m))).collect();
    let mut found: HashSet<String> = HashSet::new();
    let Ok(clips_key) = cv_core::paths::media_path_key(&root) else { return false };
    let Ok(exports_key) = cv_core::paths::media_path_key(&cfg.exports_dir()) else { return false };
    let mut files: Vec<(PathBuf, Option<String>)> = list_videos(&root).into_iter().map(|p| (p, None)).collect();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if name.eq_ignore_ascii_case(EXPORTS_DIR) || name.starts_with('.') {
                continue;
            }
            if !clips_path_allowed(&p, &clips_key, &exports_key) {
                continue;
            }
            for f in list_videos(&p) {
                files.push((f, Some(name.clone())));
            }
        }
    }
    let now = now_ms();
    for (p, folder) in files {
        if !clips_path_allowed(&p, &clips_key, &exports_key) {
            continue;
        }
        let key = p.to_string_lossy().to_lowercase();
        found.insert(key.clone());
        match known.get(&key) {
            Some((id, true)) => {
                let _ = db.set_clip_missing(*id, false);
                changed = true;
            }
            Some(_) => {}
            None => {
                if !cfg.clips.import_untracked_files {
                    continue;
                }
                // Skip files still being written.
                let modified = p.metadata().and_then(|m| m.modified()).map(system_time_ms).unwrap_or(0);
                if now - modified < 10_000 {
                    continue;
                }
                let game_id = folder.as_ref().and_then(|f| game_for_folder(db, f).ok());
                let created = parse_timestamp_ms(&p).unwrap_or(modified);
                let title = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let size = p.metadata().map(|m| m.len() as i64).unwrap_or(0);
                match db.insert_clip(&NewClip {
                    path: p.to_string_lossy().to_string(),
                    title,
                    game_id,
                    created_at: created,
                    source_start_ms: None,
                    size,
                    source: "import".into(),
                    favorite: false,
                }) {
                    Ok(_) => changed = true,
                    Err(e) => tracing::warn!("import {}: {e:#}", p.display()),
                }
            }
        }
    }
    for (path, (id, missing)) in &known {
        if !missing && !found.contains(path) && !Path::new(path).exists() {
            let _ = db.set_clip_missing(*id, true);
            changed = true;
        }
    }
    changed
}

fn clips_path_allowed(path: &Path, clips: &Path, exports: &Path) -> bool {
    cv_core::paths::media_path_key(path).is_ok_and(|key| key.starts_with(clips) && !key.starts_with(exports))
}

/// Game row for a clips sub-folder (created on first sight).
fn game_for_folder(db: &Db, folder: &str) -> anyhow::Result<i64> {
    let name = legacy_folder_to_game(folder);
    if let Some(g) = db.game_by_name(&name)? {
        return Ok(g.id);
    }
    db.upsert_game(&format!("folder:{}", merge_key(&name)), &name, "", true, now_ms())
}

fn probe_pending(sh: &Shared, db: &Db) {
    let pending = db.unprobed_clips(16).unwrap_or_default();
    if pending.is_empty() {
        return;
    }
    let thumbs = sh.cfg.read().clips.generate_thumbnails;
    let mut any = false;
    for (id, path) in pending {
        if sh.is_shutting_down() {
            break;
        }
        let p = PathBuf::from(&path);
        if media_path_allowed(&p) && p.is_file() {
            probe_and_thumb(db, id, &p, thumbs);
            any = true;
        }
    }
    if any {
        sh.emit(Event::LibraryChanged);
    }
}

fn update_disk_status(sh: &Shared, db: &Db) {
    let cfg = sh.cfg();
    let recs = db.list_recordings().unwrap_or_default();
    let (clips_count, clips_bytes) = db.clip_stats().unwrap_or((0, 0));
    let folder = Path::new(&cfg.recording.folder);
    let (free, total) = if media_path_allowed(folder) {
        crate::win::shell::disk_space(folder).unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    sh.update_status(|s| {
        s.disk.free_bytes = free;
        s.disk.total_bytes = total;
        s.disk.recordings_bytes = recs.iter().map(|r| r.size.max(0) as u64).sum();
        s.disk.recordings_count = recs.len() as u32;
        s.disk.oldest_ms = recs.iter().map(|r| r.start_ms).min();
        s.disk.clips_count = clips_count as u32;
        s.disk.clips_bytes = clips_bytes as u64;
    });
}

/// One-time: merge folders the old program created from raw window titles
/// (e.g. six "ARC Raiders" folders full of invisible characters) into clean
/// per-game folders. Every move is logged to `migration.log` in the data dir.
fn legacy_reorganize(sh: &Shared, db: &Db) -> anyhow::Result<()> {
    if db.meta_get(META_LEGACY_REORG)?.is_some() {
        return Ok(());
    }
    let cfg = sh.cfg();
    let root = PathBuf::from(&cfg.clips.folder);
    let clips = cv_core::paths::media_path_key(&root)?;
    let exports = cv_core::paths::media_path_key(&cfg.exports_dir())?;
    if !root.is_dir() {
        return Ok(()); // try again next start
    }
    let _lock = sh.library_lock.lock();
    let log_path = cv_core::paths::data_dir().join("migration.log");
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)?;
    writeln!(log, "== folder tidy-up {} ==", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"))?;
    let mut moved = 0;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name.eq_ignore_ascii_case(EXPORTS_DIR) {
            continue;
        }
        let key = cv_core::paths::media_path_key(&dir)?;
        if !clips_path_allowed(&dir, &clips, &exports) || exports.starts_with(&key) {
            continue;
        }
        let clean = sanitize_component(&legacy_folder_to_game(&name));
        if clean == name {
            continue;
        }
        let target = root.join(&clean);
        cfg.validate_clip_destination(&target)?;
        for f in std::fs::read_dir(&dir)?.flatten().map(|e| e.path()) {
            if !f.is_file() || !clips_path_allowed(&f, &clips, &exports) {
                continue;
            }
            let stem = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let ext = f.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let dest = unique_path(&target, &stem, &ext, None);
            match move_file(&f, &dest, Duration::from_secs(5)) {
                Ok(()) => {
                    writeln!(log, "{} -> {}", f.display(), dest.display())?;
                    if let Some(c) = db.clip_by_path(&f.to_string_lossy())? {
                        db.set_clip_path_and_title(c.id, &dest.to_string_lossy(), &c.title)?;
                    }
                    moved += 1;
                }
                Err(e) => writeln!(log, "FAILED {}: {e:#}", f.display())?,
            }
        }
        remove_dir_if_empty(Some(&dir));
    }
    db.meta_set(META_LEGACY_REORG, &now_ms().to_string())?;
    if moved > 0 {
        sh.log_event("info", format!("Tidied {moved} old clip(s) into per-game folders (see migration.log)"));
    }
    Ok(())
}

/// Move a recording into/out of the Kept folder (protected from retention).
pub fn set_kept(sh: &Shared, recording_id: i64, keep: bool) -> anyhow::Result<()> {
    let _lock = sh.library_lock.lock();
    sh.cfg.read().validate_media_folders()?;
    let db = Db::open_default()?;
    let rec = db.recording(recording_id)?.ok_or_else(|| anyhow::anyhow!("recording not found"))?;
    if rec.kept == keep {
        return Ok(());
    }
    let live = rec.is_live() || sh.is_live(&rec.path);
    anyhow::ensure!(!live || keep, "can't move the recording that's being written");
    let src = PathBuf::from(&rec.path);
    require_media_path(&src)?;
    let folder = PathBuf::from(&sh.cfg.read().recording.folder);
    let dest_dir = if keep { folder.join(KEPT_DIR) } else { folder };
    if live || sh.recording_sources.contains(&src) {
        if !keep {
            let source_key = cv_core::paths::media_path_key(&src)?;
            let folder_key = cv_core::paths::media_path_key(&folder)?;
            anyhow::ensure!(source_key.parent() == Some(folder_key.as_path()),
                "This recording is in use by a save. Try Unkeep after the save finishes.");
        }
        // Flag Keep immediately and leave the path in place. The library
        // scanner moves it once the writer and all saves release the file.
        db.set_recording_kept(recording_id, keep, &rec.path)?;
        sh.emit(Event::RecordingsChanged);
        return Ok(());
    }
    let dest = kept_destination(&src, &dest_dir)?;
    move_file(&src, &dest, Duration::from_secs(10))?;
    db.set_recording_kept(recording_id, keep, &dest.to_string_lossy())?;
    sh.emit(Event::RecordingsChanged);
    Ok(())
}

fn kept_destination(source: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let stem = source.file_stem().and_then(|stem| stem.to_str()).ok_or_else(|| anyhow::anyhow!("Invalid recording filename"))?;
    let extension = source.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    let destination = unique_path(dir, stem, extension, Some(source));
    require_media_path(&destination)?;
    Ok(destination)
}

#[cfg(test)]
mod capture_time_tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone};

    fn named_in(path: &Path, offset_hours: i32) -> i64 {
        FixedOffset::east_opt(offset_hours * 3600).unwrap()
            .from_local_datetime(&parse_wall_time(path).unwrap()).single().unwrap().timestamp_millis()
    }

    #[test]
    fn native_archive_uses_capture_time_across_zones_and_collision_suffixes() {
        let original = Path::new("2026-01-15 12-00-00.mp4");
        let anchor = named_in(original, -7) + 321;
        let info = MediaInfo {
            fragmented: true,
            start_ms: Some(anchor),
            capture_name: Some(original.to_string_lossy().into_owned()),
            ..Default::default()
        };
        for name in [
            "2026-01-15 12-00-00.mp4",
            "2026-01-15 12-00-00 (2).mp4",
            "Kept/2026-01-15 12-00-00 (2) (3).MP4",
            "Replay 2026-01-15T12-00-00.mp4",
        ] {
            let path = Path::new(name);
            let named = named_in(path, -5);
            assert_ne!(anchor, named);
            assert_eq!(archive_start_ms(path, Some(named), None, &info), Some(anchor), "{name}");
        }

        let renamed = Path::new("2026-01-15 12-30-00 (2).mp4");
        let named = named_in(renamed, -5);
        assert_eq!(archive_start_ms(renamed, Some(named), None, &info), Some(named));
        assert_eq!(archive_start_ms(Path::new("Recording.mp4"), None, None, &info), Some(anchor));
    }

    #[test]
    fn native_archive_keeps_both_sides_of_a_dst_fold() {
        let early = Path::new("2026-11-01 01-30-00.mp4");
        let late = Path::new("2026-11-01 01-30-00 (2).mp4");
        let ambiguous_earliest = named_in(early, -6);
        for (path, anchor) in [(early, ambiguous_earliest + 111), (late, named_in(late, -7) + 222)] {
            let info = MediaInfo {
                fragmented: true,
                start_ms: Some(anchor),
                capture_name: Some("2026-11-01 01-30-00.mp4".into()),
                ..Default::default()
            };
            assert_eq!(archive_start_ms(path, Some(ambiguous_earliest), None, &info), Some(anchor));
        }
    }

    #[test]
    fn legacy_archive_preserves_an_indexed_anchor_and_reads_old_headers() {
        let path = Path::new("2026-01-15 12-00-00.mp4");
        let anchor = named_in(path, -7) + 654;
        let elsewhere = named_in(path, 0);
        let header: cv_media::recorder::SegmentMeta =
            serde_json::from_value(serde_json::json!({ "at_s": 0.0, "start_ms": anchor, "slots": [] })).unwrap();
        assert_eq!(header.start_ms, Some(anchor));
        assert!(header.capture_name.is_none());
        let info = MediaInfo { fragmented: true, start_ms: header.start_ms, ..Default::default() };
        assert_eq!(archive_start_ms(path, Some(elsewhere), Some(anchor), &info), Some(anchor));
        assert_eq!(archive_start_ms(path, Some(anchor - 654), None, &info), Some(anchor));

        let info = MediaInfo::default();
        assert_eq!(archive_start_ms(path, Some(elsewhere), None, &info), Some(elsewhere));
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use cv_media::mp4::frag::{FragWriter, TrackRun};
    use cv_media::mp4::{Codec, SampleRef, TrackSpec};
    use cv_media::recorder::SegmentMeta;
    use std::os::windows::fs::MetadataExt;

    fn recording(path: &Path, start: i64, native: bool) -> anyhow::Result<(SegmentInfo, i64)> {
        // The MP4 is only parsed for structure and timestamps. No decoder runs.
        let track = TrackSpec {
            id: 1,
            timescale: 1000,
            codec: Codec::h264_bt709(vec![1, 0, 0, 0, 255, 224, 0]),
            width: 16,
            height: 16,
            name: String::from("Synthetic"),
            enabled: true,
            default_duration: 1000,
        };
        let header = SegmentMeta { start_ms: Some(start), ..Default::default() };
        let metadata = serde_json::to_vec(&header)?;
        let mut writer = FragWriter::create(path, &[track], 0, native.then_some(metadata.as_slice()))?;
        let samples = [SampleRef { data: &[0; 2000], duration: 1000, sync: true, cts: 0 }];
        writer.write_fragment(&[TrackRun { track_id: 1, base_time: 0, samples: &samples }])?;
        writer.finish()?;

        let info = path.metadata()?;
        Ok((SegmentInfo {
            path: path.to_path_buf(),
            start_ms: start,
            end_ms: start + 1000,
            size: info.len(),
            in_progress: false,
            kept: false,
        }, info.last_write_time() as i64))
    }

    #[test]
    fn disk_cleanup_skips_protected_candidates_and_stops_after_success() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let archive = temp.path().join("archive");
        let kept = archive.join(KEPT_DIR);
        std::fs::create_dir_all(&kept)?;
        let protected = kept.join("saved-native.mp4");
        recording(&protected, 1, true)?;

        let make = |name: &str, start, native| recording(&archive.join(name), start, native);
        let (legacy, legacy_ft) = make("legacy.mp4", 0, false)?;
        let (locked, locked_ft) = make("locked.mp4", 1_000, true)?;
        let (registered, registered_ft) = make("registered.mp4", 2_000, true)?;
        let (stale, stale_ft) = make("stale.mp4", 3_000, true)?;
        let (native, native_ft) = make("native.mp4", 5_000, true)?;
        let (spare, spare_ft) = make("spare.mp4", 6_000, true)?;
        let linked_path = archive.join("kept-alias.mp4");
        std::fs::hard_link(&protected, &linked_path)?;
        let info = linked_path.metadata()?;
        let linked = SegmentInfo {
            path: linked_path,
            start_ms: 4_000,
            end_ms: 5_000,
            size: info.len(),
            in_progress: false,
            kept: false,
        };

        let _lock = OpenOptions::new().read(true).share_mode(0).open(&locked.path)?;
        let filetimes = [
            legacy_ft, locked_ft, registered_ft, stale_ft.wrapping_add(1),
            info.last_write_time() as i64, native_ft, spare_ft,
        ];
        let saved = HashSet::from([cv_core::paths::media_path_key(&registered.path)?]);
        let segments = [legacy, locked, registered, stale, linked, native, spare];
        let key = cv_core::paths::media_path_key(&archive)?;
        let policy = Policy {
            keep_footage_ms: 7_000,
            max_age_ms: 0,
            max_total_bytes: 0,
            min_free_bytes: 1_500,
        };
        let mut attempted = 0;
        let removed = apply_deletions(&segments, 7_000, 0, policy, |segment, reason| {
            assert_eq!(reason, Reason::LowDisk);
            let filetime = filetimes[attempted];
            attempted += 1;
            delete_archive_candidate(segment, filetime, &key, &saved).unwrap_or(Deletion::Skipped)
        }, || Some(2_000));
        assert_eq!(attempted, 6);
        assert_eq!(removed, vec![(&segments[5], Reason::LowDisk)]);
        for segment in &segments {
            assert_eq!(segment.path.exists(), segment.path != segments[5].path);
        }
        assert!(protected.is_file());
        Ok(())
    }
}
