//! Queue-time ownership of recording media. Each accepted save keeps its exact
//! cut plan and the files it will read until the worker finishes or cancels.

use crate::clips::plan;
use crate::shared::{media_path_allowed, require_media_path, same_path, Footage, Shared};
use anyhow::{Context, Result};
use cv_core::db::Db;
use cv_media::cut::{cut, CutOutput, CutSource, CutSpan};
use cv_media::mp4::reader::Mp4Reader;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

const MAX_LEASES: usize = 16;
const MAX_OPEN_SOURCES: usize = 1024;
// Wall-clock selections are in whole milliseconds. The media clock is finer.
const BOUNDARY_TOLERANCE_S: f64 = 0.001;

#[derive(Default)]
pub struct SourceLeases(Mutex<Vec<Weak<SourceFiles>>>);

struct SourceFiles(Mutex<Vec<SourceFile>>);

struct SourceFile {
    path: PathBuf,
    key: PathBuf,
    // Deny delete/rename even outside the service, while an active recorder
    // may continue writing. Open the canonical path so aliases can't retarget
    // a queued read by changing a link.
    _file: File,
}

pub struct PinnedFootage {
    footage: Vec<Footage>,
    paths: Vec<Result<PathBuf>>,
    files: Arc<SourceFiles>,
}

pub struct RecordingSource {
    parts: Vec<CutSource>,
    pub starts: Vec<i64>,
    _files: Arc<SourceFiles>,
}

impl SourceLeases {
    /// Called with library_lock for archive/buffer selection. Preparing media
    /// uses the returned handles and does not hold the library lock.
    pub fn pin(&self, footage: Vec<Footage>, from_ms: i64, to_ms: i64) -> Result<PinnedFootage> {
        self.pin_checked(footage, from_ms, to_ms, require_media_path)
    }

    fn pin_checked(
        &self,
        mut footage: Vec<Footage>,
        from_ms: i64,
        to_ms: i64,
        check_path: impl Fn(&Path) -> Result<()>,
    ) -> Result<PinnedFootage> {
        footage.retain(|segment| segment.start_ms < to_ms && segment.end_ms() > from_ms
            && segment.duration_s.is_finite() && segment.duration_s > 0.0);
        anyhow::ensure!(!footage.is_empty(), "nothing was recorded in that time range");

        let mut leases = self.0.lock();
        let active: Vec<_> = leases.iter().filter_map(Weak::upgrade).collect();
        leases.retain(|lease| lease.strong_count() > 0);
        anyhow::ensure!(
            active.len() < MAX_LEASES
                && active.iter().map(|files| files.0.lock().len()).sum::<usize>() + footage.len() <= MAX_OPEN_SOURCES,
            "Too many recording sources are held by saves. Wait for a save to finish or cancel one, then try again."
        );
        let mut files = Vec::with_capacity(footage.len());
        let mut paths = Vec::with_capacity(footage.len());
        for segment in &footage {
            let file = (|| -> Result<SourceFile> {
                check_path(&segment.path)?;
                let path = segment.path.canonicalize()
                    .with_context(|| format!("Recording source is unavailable: {}", segment.path.display()))?;
                check_path(&path)?;
                let file = hold_file(&path)
                    .with_context(|| format!("Could not hold recording source: {}", path.display()))?;
                anyhow::ensure!(file.metadata()?.is_file(), "Recording source is not a file: {}", path.display());
                let key = cv_core::paths::media_path_key(&path)?;
                Ok(SourceFile { path, key, _file: file })
            })();
            paths.push(file.map(|file| {
                let path = file.path.clone();
                files.push(file);
                path
            }));
        }
        let files = Arc::new(SourceFiles(Mutex::new(files)));
        leases.push(Arc::downgrade(&files));
        Ok(PinnedFootage { footage, paths, files })
    }

    #[cfg(test)]
    pub fn keys(&self) -> HashSet<PathBuf> {
        let mut keys = HashSet::new();
        for files in self.0.lock().iter().filter_map(Weak::upgrade) {
            keys.extend(files.0.lock().iter().map(|file| file.key.clone()));
        }
        keys
    }

    pub fn contains(&self, path: &Path) -> bool {
        cv_core::paths::media_path_key(path).is_ok_and(|key| self.0.lock().iter()
            .filter_map(Weak::upgrade).any(|files| files.0.lock().iter().any(|file| file.key == key)))
    }
}

fn hold_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0).open(path)
}

impl PinnedFootage {
    pub fn prepare(mut self, from_ms: i64, to_ms: i64) -> Result<RecordingSource> {
        // Keep unavailable rows at their indexed duration for the planner.
        // If an unavailable row actually supplies coverage, surface its error.
        // Use original paths for ordering, and open only the held canonical paths.
        let readers: Vec<_> = self.footage.iter_mut().zip(self.paths).map(|(segment, path)| {
            path.and_then(|path| {
                // Old rows can include an AAC tail beyond the pictures.
                let reader = Mp4Reader::open(&path)?;
                let video_s = reader.video_duration_secs().with_context(|| {
                    format!("Recording source has no video: {}", path.display())
                })?;
                segment.duration_s = segment.duration_s.min(video_s);
                Ok((path, reader))
            })
        }).collect();
        let mut parts = Vec::new();
        let mut starts = Vec::new();
        for mut part in plan(&self.footage, from_ms, to_ms) {
            // Skip sub-millisecond slices and ranges wholly inside a picture outage.
            let Some(end) = part.to_s.filter(|&end| end > part.from_s + BOUNDARY_TOLERANCE_S) else { continue };
            let index = self.footage.iter().position(|segment| segment.path == part.path)
                .context("recording source bounds are missing")?;
            let (path, reader) = readers[index].as_ref().map_err(|error| anyhow::anyhow!("{error:#}"))?;
            if reader.video_has_picture(part.from_s, end)? {
                starts.push(self.footage[index].start_ms);
                part.path = path.clone();
                parts.push(part);
            }
        }
        anyhow::ensure!(!parts.is_empty(), "nothing was recorded in that time range");
        let part_paths: HashSet<_> = parts.iter().map(|part| part.path.as_path()).collect();
        self.files.0.lock().retain(|file| part_paths.contains(file.path.as_path()));
        Ok(RecordingSource { parts, starts, _files: self.files })
    }
}

impl RecordingSource {
    pub fn cut(
        &self,
        dest: &Path,
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<(CutOutput, i64)> {
        let start_ms = self.starts[0] + (self.parts[0].from_s * 1000.0).round() as i64;
        let result = cut(&self.parts, dest, Some(start_ms), progress, cancel).and_then(|out| {
            verify_spans(&self.parts, &out.spans)?;
            Ok((out, start_ms))
        });
        result.inspect_err(|_| {
            let _ = std::fs::remove_file(dest);
        })
    }
}

fn verify_spans(parts: &[CutSource], spans: &[CutSpan]) -> Result<()> {
    anyhow::ensure!(spans.len() == parts.len() && parts.iter().zip(spans).enumerate()
        .all(|(index, (part, span))| span.source_index == index
            && (span.from_s - part.from_s).abs() <= BOUNDARY_TOLERANCE_S
            && part.to_s.is_some_and(|to| (span.to_s - to).abs() <= BOUNDARY_TOLERANCE_S)),
        "Recording coverage changed before the cut finished. The incomplete output was discarded.");
    Ok(())
}

/// Read the indexed archive under library_lock. The engine files closed
/// segments before publishing a successor's live extent.
pub fn archive_footage(sh: &Shared, live: Option<Footage>, from_ms: i64, to_ms: i64) -> Result<Vec<Footage>> {
    let db = Db::open_default()?;
    let mut footage: Vec<_> = db.list_recordings()?.into_iter()
        .filter(|recording| recording.probed && !recording.is_live()
            && !sh.is_live(&recording.path)
            && recording.start_ms < to_ms && recording.end_ms() > from_ms
            && media_path_allowed(Path::new(&recording.path)))
        .map(|recording| Footage {
            path: PathBuf::from(recording.path),
            start_ms: recording.start_ms,
            duration_s: recording.duration,
        }).collect();
    if let Some(live) = live {
        if sh.is_live(&live.path.to_string_lossy()) && media_path_allowed(&live.path)
            && !footage.iter().any(|part| same_path(&part.path.to_string_lossy(), &live.path.to_string_lossy())) {
            footage.push(live);
        }
    }
    Ok(footage)
}

pub fn archived_range(sh: &Shared, from_ms: i64, to_ms: i64) -> Result<RecordingSource> {
    anyhow::ensure!(to_ms > from_ms, "the end is before the start");
    anyhow::ensure!(to_ms.saturating_sub(from_ms) <= 6 * 3600 * 1000, "clips are limited to 6 hours");
    let pinned = {
        let _lock = sh.library_lock.lock();
        let live = {
            let status = sh.status.lock();
            let recording = &status.recording;
            (recording.active && recording.bytes > 0).then(|| Footage {
                path: PathBuf::from(&recording.path),
                start_ms: recording.started_ms,
                duration_s: recording.written_until_ms.saturating_sub(recording.started_ms) as f64 / 1000.0,
            })
        };
        let footage = archive_footage(sh, live, from_ms, to_ms)?;
        sh.recording_sources.pin(footage, from_ms, to_ms)?
    };
    pinned.prepare(from_ms, to_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_blocks_move_or_delete_and_allows_recorder_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.mp4");
        let mut writer = File::create(&path).unwrap();
        let sources = SourceLeases::default();
        let footage = vec![Footage { path: path.clone(), start_ms: 0, duration_s: 10.0 }];
        let lease = sources.pin_checked(footage.clone(), 0, 10_000, |_| Ok(())).unwrap();
        let other = sources.pin_checked(footage, 0, 10_000, |_| Ok(())).unwrap();
        assert!(sources.contains(&path));
        std::io::Write::write_all(&mut writer, b"after the save queued").unwrap();
        drop(writer);
        let dest = dir.path().join("kept.mp4");
        assert!(std::fs::rename(&path, &dest).is_err());
        drop(lease);
        assert!(sources.contains(&path));
        assert!(std::fs::remove_file(&path).is_err());
        drop(other);
        assert!(!sources.contains(&path));
        std::fs::rename(&path, &dest).unwrap();
    }

    #[test]
    fn missing_required_source_releases_earlier_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.mp4");
        write_picture_runs(&first, &[(0, 2000)]).unwrap();
        let footage = vec![
            Footage { path: first.clone(), start_ms: 0, duration_s: 2.0 },
            Footage { path: dir.path().join("absent.mp4"), start_ms: 2_000, duration_s: 2.0 },
        ];
        let sources = SourceLeases::default();
        let pinned = sources.pin_checked(footage, 0, 4_000, |_| Ok(())).unwrap();
        assert!(pinned.prepare(0, 4_000).is_err());
        assert!(sources.keys().is_empty());
        std::fs::remove_file(first).unwrap();
    }

    fn write_picture_runs(path: &Path, picture_runs: &[(u64, u32)]) -> Result<()> {
        use cv_media::mp4::frag::{FragWriter, TrackRun};
        use cv_media::mp4::{Codec, SampleRef, TrackSpec};

        let spec = TrackSpec {
            id: 1, timescale: 1000, codec: Codec::h264_bt709(vec![1, 0, 0, 0, 255, 224, 0]),
            width: 16, height: 16, name: "Picture".into(), enabled: true, default_duration: 1000,
        };
        let samples: Vec<_> = picture_runs.iter().enumerate().map(|(index, &(_, duration))| {
            [SampleRef { data: &[1], duration, sync: index == 0, cts: 0 }]
        }).collect();
        let runs: Vec<_> = picture_runs.iter().zip(&samples).map(|(&(base_time, _), samples)| {
            TrackRun { track_id: 1, base_time, samples }
        }).collect();
        let mut writer = FragWriter::create(path, &[spec], 0, None)?;
        writer.write_fragment(&runs)?;
        writer.finish()?;
        Ok(())
    }

    #[test]
    fn a_redundant_unavailable_row_is_ignored_but_needed_coverage_fails() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("a-present.mp4");
        let alternate = dir.path().join("b-unavailable.mp4");
        let registry = SourceLeases::default();
        let prepare = || {
            let footage = vec![
                Footage { path: alternate.clone(), start_ms: 0, duration_s: 8.0 },
                Footage { path: first.clone(), start_ms: 0, duration_s: 8.0 },
            ];
            registry.pin_checked(footage, 2000, 5000, |_| Ok(()))?.prepare(2000, 5000)
        };

        write_picture_runs(&first, &[(0, 8000)])?;
        let source = prepare()?;
        assert_eq!(source.parts.len(), 1);
        assert_eq!(source.parts[0].path, first.canonicalize()?);
        drop(source);

        write_picture_runs(&alternate, &[(0, 8000)])?;
        let exclusive = OpenOptions::new().read(true).share_mode(0).open(&alternate)?;
        assert_eq!(prepare()?.parts[0].path, first.canonicalize()?);

        // The same catalog rows now require the alternate after the usable
        // video's observed end invalidates the recorded 8-second estimate.
        write_picture_runs(&first, &[(0, 4000)])?;
        let error = prepare().err().context("Unavailable footage was silently dropped")?;
        assert!(format!("{error:#}").contains("b-unavailable.mp4"));
        assert!(!registry.contains(&first));
        drop(exclusive);
        assert_eq!(prepare()?.parts[0].path, alternate.canonicalize()?);
        Ok(())
    }

    #[test]
    fn preparation_rejects_gap_only_and_keeps_a_cut_across_the_gap() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("stalled.mp4");
        write_picture_runs(&path, &[(0, 1000), (5000, 1000)])?;
        let registry = SourceLeases::default();
        let prepare = |from, to| {
            registry.pin_checked(vec![Footage { path: path.clone(), start_ms: 0, duration_s: 6.0 }],
                from, to, |_| Ok(()))?.prepare(from, to)
        };
        assert!(prepare(2000, 3000).is_err());
        assert!(!registry.contains(&path));
        let source = prepare(500, 5500)?;
        assert_eq!(source.parts.len(), 1);
        assert_eq!(source.parts[0].from_s, 0.5);
        assert_eq!(source.parts[0].to_s, Some(5.5));
        assert!(registry.contains(&path));
        Ok(())
    }

    #[test]
    fn rejects_lost_or_shortened_spans_but_accepts_preexisting_gap() {
        let footage = [
            Footage { path: "first.mp4".into(), start_ms: 1_000, duration_s: 2.0 },
            Footage { path: "second.mp4".into(), start_ms: 4_000, duration_s: 2.0 },
        ];
        let parts = plan(&footage, 0, 7_000);
        assert_eq!(parts.len(), 2);
        let mut spans = vec![
            CutSpan { source_index: 0, from_s: 0.0, to_s: 2.0, output_start_s: 0.0 },
            CutSpan { source_index: 1, from_s: 0.0, to_s: 2.0, output_start_s: 2.0 },
        ];
        assert!(verify_spans(&parts, &spans).is_ok());
        spans[1].to_s = 1.9;
        assert!(verify_spans(&parts, &spans).is_err());
        assert!(verify_spans(&parts, &spans[..1]).is_err());
    }
}
