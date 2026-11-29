//! Deciding which continuous-recording segments to delete.
//!
//! Pure logic so it can be tested exhaustively; the service supplies the
//! segment list and free-space figure and performs the deletions.
//!
//! Retention is measured in *recorded time*, like the old program's "keep
//! the last 48 recordings": time the PC is switched off doesn't eat into it.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct SegmentInfo {
    pub path: PathBuf,
    pub start_ms: i64,
    pub end_ms: i64,
    pub size: u64,
    /// The recorder is still writing this file.
    pub in_progress: bool,
    /// The user asked to keep this one.
    pub kept: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    /// Recorded time to keep in milliseconds (newest first).
    pub keep_footage_ms: i64,
    /// Also delete anything that ended longer ago than this. 0 = no age limit.
    pub max_age_ms: i64,
    /// 0 = unlimited.
    pub max_total_bytes: u64,
    pub min_free_bytes: u64,
}

impl Policy {
    pub fn from_config(cfg: &crate::config::RecordingConfig) -> Self {
        Self {
            keep_footage_ms: i64::from(cfg.history_minutes()) * 60_000,
            max_age_ms: cfg.max_age_days as i64 * 86_400_000,
            max_total_bytes: cfg.max_storage_gb as u64 * 1024 * 1024 * 1024,
            min_free_bytes: cfg.min_free_space_gb as u64 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// More footage than the retention setting.
    Footage,
    /// Older than the optional age limit.
    Age,
    TotalSize,
    LowDisk,
}

/// Predict the deletions (oldest first) if every candidate can be removed.
///
/// Rules:
/// 1. Never touch the in-progress segment or kept segments.
/// 2. Walking from newest to oldest, keep segments until `keep_footage`
///    is covered (the segment that crosses the line is kept, so at least that
///    much footage always remains); delete the rest.
/// 3. Optionally delete segments that ended more than `max_age` ago.
/// 4. While total size exceeds `max_total_bytes`, delete the oldest.
/// 5. While free space is below `min_free_bytes`, delete the oldest.
pub fn select_for_deletion(
    segments: &[SegmentInfo],
    now_ms: i64,
    free_bytes: u64,
    policy: Policy,
) -> Vec<(PathBuf, Reason)> {
    let available = std::cell::Cell::new(free_bytes);
    apply_deletions(
        segments,
        now_ms,
        free_bytes,
        policy,
        |segment, _| {
            available.set(available.get().saturating_add(segment.size));
            Deletion::Removed
        },
        || Some(available.get()),
    )
    .into_iter()
    .map(|(segment, reason)| (segment.path.clone(), reason))
    .collect()
}

/// Outcome of checking and attempting a candidate. Only removed files can
/// relieve disk pressure. A missing file can still reduce the catalog total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletion {
    Removed,
    Missing,
    Skipped,
    Stop,
}

/// Apply the footage and age rules, then visit remaining candidates oldest
/// first until the storage and free-space targets are satisfied. Playable
/// segments can contribute to the time window even when deletion skips them.
pub fn apply_deletions<'a>(
    segments: &'a [SegmentInfo],
    now_ms: i64,
    free_bytes: u64,
    policy: Policy,
    mut attempt: impl FnMut(&SegmentInfo, Reason) -> Deletion,
    mut measure_free: impl FnMut() -> Option<u64>,
) -> Vec<(&'a SegmentInfo, Reason)> {
    // Count overlapping copies only once. Offline gaps use no footage budget.
    let mut spans: Vec<_> = segments.iter()
        .filter(|s| !s.kept && s.end_ms > s.start_ms)
        .map(|s| (s.start_ms, s.end_ms)).collect();
    spans.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (start, end) in spans {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let mut remaining = policy.keep_footage_ms.max(0);
    let mut cutoff = if remaining == 0 { i64::MAX } else { i64::MIN };
    for (start, end) in merged.into_iter().rev() {
        let length = end.saturating_sub(start);
        if remaining <= length {
            cutoff = end.saturating_sub(remaining);
            break;
        }
        remaining -= length;
    }

    let mut candidates: Vec<_> = segments.iter().filter(|s| !s.in_progress && !s.kept).collect();
    let oldest_first = |a: &SegmentInfo, b: &SegmentInfo| {
        a.start_ms.cmp(&b.start_ms).then_with(|| a.path.cmp(&b.path))
    };
    candidates.sort_unstable_by(|a, b| oldest_first(a, b));

    let mut total = segments.iter().fold(0u64, |bytes, s| bytes.saturating_add(s.size));
    let mut free = Some(free_bytes);
    let mut removed = Vec::new();
    let mut try_delete = |s: &'a SegmentInfo, reason, total: &mut u64, free: &mut Option<u64>| {
        match attempt(s, reason) {
            Deletion::Removed => {
                *total = total.saturating_sub(s.size);
                if free.is_some_and(|bytes| bytes < policy.min_free_bytes) {
                    *free = measure_free();
                }
                removed.push((s, reason));
            }
            Deletion::Missing => *total = total.saturating_sub(s.size),
            Deletion::Skipped => {}
            Deletion::Stop => return false,
        }
        true
    };

    let mut remaining = Vec::new();
    let mut stopped = false;
    for s in candidates {
        let expired = if s.end_ms <= cutoff {
            Some(Reason::Footage)
        } else if policy.max_age_ms > 0 && s.end_ms < now_ms.saturating_sub(policy.max_age_ms) {
            Some(Reason::Age)
        } else {
            None
        };
        if let Some(reason) = expired {
            if !try_delete(s, reason, &mut total, &mut free) {
                stopped = true;
                break;
            }
        } else {
            remaining.push(s);
        }
    }

    if !stopped {
        for s in remaining {
            let reason = if policy.max_total_bytes > 0 && total > policy.max_total_bytes {
                Reason::TotalSize
            } else if free.is_some_and(|bytes| bytes < policy.min_free_bytes) {
                Reason::LowDisk
            } else {
                break;
            };
            if !try_delete(s, reason, &mut total, &mut free) {
                break;
            }
        }
    }
    removed.sort_unstable_by(|(a, _), (b, _)| oldest_first(a, b));
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;
    const GB: u64 = 1024 * 1024 * 1024;

    fn seg(name: &str, start_h: i64, size_gb: u64) -> SegmentInfo {
        SegmentInfo {
            path: PathBuf::from(name),
            start_ms: start_h * H,
            end_ms: (start_h + 1) * H,
            size: size_gb * GB,
            in_progress: false,
            kept: false,
        }
    }

    fn policy(keep_h: i64) -> Policy {
        Policy { keep_footage_ms: keep_h * H, max_age_ms: 0, max_total_bytes: 0, min_free_bytes: 0 }
    }

    fn names(v: &[(PathBuf, Reason)]) -> Vec<String> {
        v.iter().map(|(p, _)| p.to_string_lossy().to_string()).collect()
    }

    #[test]
    fn keeps_hours_of_footage_not_wall_clock() {
        // Three 1h recordings spread over a week (PC off in between).
        let segs = vec![seg("mon", 0, 1), seg("wed", 48, 1), seg("sun", 144, 1)];
        // 2h of footage: keep sun + wed, delete mon, even though wed is days old.
        let d = select_for_deletion(&segs, 1000 * H, 100 * GB, policy(2));
        assert_eq!(names(&d), vec!["mon"]);
        assert_eq!(d[0].1, Reason::Footage);
        // 48h budget: nothing deleted, however old.
        assert!(select_for_deletion(&segs, 10_000 * H, 100 * GB, policy(48)).is_empty());
    }

    #[test]
    fn matches_old_program_on_real_shape() {
        // 48 one-hour files over 5 days + the live one: old program kept 48.
        let mut segs: Vec<SegmentInfo> = (0..48).map(|i| seg(&format!("r{i:02}"), i * 3, 13)).collect();
        let mut live = seg("live", 200, 1);
        live.in_progress = true;
        live.end_ms = live.start_ms + H / 2;
        segs.push(live);
        let d = select_for_deletion(&segs, 201 * H, 800 * GB, policy(48));
        // 47 newest complete files + half-hour live file = 47.5h < 48 -> the
        // oldest is the one crossing the line, so nothing is deleted.
        assert!(d.is_empty(), "{:?}", names(&d));
    }

    #[test]
    fn overlapping_files_count_once_in_a_short_window() {
        let mut spans = vec![seg("expired", 0, 0), seg("needed", 0, 0), seg("first", 0, 0), seg("copy", 0, 0)];
        for (s, (from, to)) in spans.iter_mut().zip([(0, 60), (60, 300), (400, 760), (400, 760)]) {
            s.start_ms = from * 1000;
            s.end_ms = to * 1000;
        }
        let mut p = policy(1);
        p.keep_footage_ms = 600_000;
        assert_eq!(names(&select_for_deletion(&spans, 1_000_000, GB, p)), vec!["expired"]);
    }

    #[test]
    fn segment_crossing_the_budget_is_kept() {
        let segs = vec![seg("a", 0, 1), seg("b", 1, 1), seg("c", 2, 1)];
        let mut p = policy(1);
        p.keep_footage_ms = H + H / 2;
        assert_eq!(names(&select_for_deletion(&segs, 3 * H, 100 * GB, p)), vec!["a"]);
    }

    #[test]
    fn live_segment_counts_but_is_never_deleted() {
        let mut segs = vec![seg("old", 0, 1), seg("live", 1, 1)];
        segs[1].in_progress = true;
        assert_eq!(names(&select_for_deletion(&segs, 2 * H, 100 * GB, policy(1))), vec!["old"]);
        let p = Policy { keep_footage_ms: 0, max_age_ms: 0, max_total_bytes: 1, min_free_bytes: 1000 * GB };
        assert_eq!(names(&select_for_deletion(&segs, 2 * H, 0, p)), vec!["old"]);
    }

    #[test]
    fn kept_segments_are_exempt_and_dont_use_budget() {
        let mut segs = vec![seg("a", 0, 1), seg("b", 1, 1), seg("c", 2, 1)];
        segs[2].kept = true;
        assert_eq!(names(&select_for_deletion(&segs, 3 * H, 100 * GB, policy(1))), vec!["a"]);
    }

    #[test]
    fn optional_age_limit() {
        let segs = vec![seg("a", 0, 1), seg("b", 100, 1)];
        let p = Policy { keep_footage_ms: 1000 * H, max_age_ms: 24 * H, max_total_bytes: 0, min_free_bytes: 0 };
        let d = select_for_deletion(&segs, 110 * H, 100 * GB, p);
        assert_eq!(names(&d), vec!["a"]);
        assert_eq!(d[0].1, Reason::Age);
    }

    #[test]
    fn total_size_cap() {
        let segs = vec![seg("a", 0, 5), seg("b", 1, 5), seg("c", 2, 5), seg("d", 3, 5)];
        let p = Policy { keep_footage_ms: 1000 * H, max_age_ms: 0, max_total_bytes: 11 * GB, min_free_bytes: 0 };
        let d = select_for_deletion(&segs, 4 * H, 100 * GB, p);
        assert_eq!(names(&d), vec!["a", "b"]);
        assert!(d.iter().all(|(_, r)| *r == Reason::TotalSize));
    }

    #[test]
    fn low_disk_space() {
        let segs = vec![seg("c", 2, 3), seg("a", 0, 3), seg("b", 1, 3)];
        let p = Policy { keep_footage_ms: 1000 * H, max_age_ms: 0, max_total_bytes: 0, min_free_bytes: 10 * GB };
        let d = select_for_deletion(&segs, 4 * H, 5 * GB, p);
        assert_eq!(names(&d), vec!["a", "b"]);
        assert!(d.iter().all(|(_, r)| *r == Reason::LowDisk));
    }

    #[test]
    fn footage_deletions_count_towards_free_space() {
        let segs = vec![seg("a", 0, 4), seg("b", 10, 4)];
        let p = Policy { keep_footage_ms: H, max_age_ms: 0, max_total_bytes: 0, min_free_bytes: 6 * GB };
        let d = select_for_deletion(&segs, 12 * H, 3 * GB, p);
        assert_eq!(names(&d), vec!["a"]);
    }
    #[test]
    fn protected_and_failed_files_do_not_supply_disk_space() {
        let mut protected = seg("legacy", 0, 0);
        protected.size = 3_000;
        let mut native = seg("native", 1, 0);
        native.size = 2_000;
        let mut fallback = seg("fallback", 2, 0);
        fallback.size = 2_000;
        let segments = [protected, native, fallback];
        let p = Policy { min_free_bytes: 1_500, ..policy(3) };
        let mut attempts = Vec::new();
        let removed = apply_deletions(&segments, 3 * H, 0, p, |s, reason| {
            assert_eq!(reason, Reason::LowDisk);
            attempts.push(s.path.clone());
            if s.path == PathBuf::from("legacy") { Deletion::Skipped } else { Deletion::Removed }
        }, || Some(2_000));
        assert_eq!(attempts, vec![PathBuf::from("legacy"), PathBuf::from("native")]);
        assert_eq!(removed, vec![(&segments[1], Reason::LowDisk)]);
    }

    #[test]
    fn failed_expiry_leaves_disk_pressure_for_the_next_candidate() {
        let segments = [seg("old", 0, 4), seg("native", 10, 4), seg("spare", 11, 4)];
        let p = Policy { min_free_bytes: 6 * GB, ..policy(2) };
        let mut attempts = Vec::new();
        let removed = apply_deletions(&segments, 12 * H, 3 * GB, p, |s, reason| {
            attempts.push((s.path.clone(), reason));
            if reason == Reason::Footage { Deletion::Skipped } else { Deletion::Removed }
        }, || Some(7 * GB));
        assert_eq!(names(&attempts), vec!["old", "native"]);
        assert_eq!(removed, vec![(&segments[1], Reason::LowDisk)]);
    }

    #[test]
    fn volume_measurement_cannot_be_replaced_by_logical_size() {
        let segments = [seg("sparse", 0, 10), seg("native", 1, 4), seg("spare", 2, 4)];
        let p = Policy { min_free_bytes: 6 * GB, ..policy(3) };
        let mut measurements = [Some(3 * GB), Some(7 * GB)].into_iter();
        let removed = apply_deletions(&segments, 3 * H, 3 * GB, p, |_, _| Deletion::Removed,
            || measurements.next().expect("Unexpected extra removal"));
        assert_eq!(removed, vec![(&segments[0], Reason::LowDisk), (&segments[1], Reason::LowDisk)]);
    }

    #[test]
    fn unavailable_measurement_stops_disk_only_deletions() {
        let segments = [seg("a", 0, 4), seg("b", 1, 4)];
        let p = Policy { min_free_bytes: 6 * GB, ..policy(2) };
        let removed = apply_deletions(&segments, 2 * H, 3 * GB, p, |_, _| Deletion::Removed, || None);
        assert_eq!(removed, vec![(&segments[0], Reason::LowDisk)]);
    }

    #[test]
    fn a_missing_row_reduces_catalog_usage_without_crediting_disk_space() {
        let segments = [seg("missing", 0, 4), seg("native", 1, 4), seg("spare", 2, 4)];
        let p = Policy { min_free_bytes: 6 * GB, max_total_bytes: 8 * GB, ..policy(3) };
        let mut attempts = Vec::new();
        let removed = apply_deletions(&segments, 3 * H, 3 * GB, p, |s, reason| {
            attempts.push((s.path.clone(), reason));
            if s.path == PathBuf::from("missing") { Deletion::Missing } else { Deletion::Removed }
        }, || Some(7 * GB));
        assert_eq!(attempts, vec![(PathBuf::from("missing"), Reason::TotalSize), (PathBuf::from("native"), Reason::LowDisk)]);
        assert_eq!(removed, vec![(&segments[1], Reason::LowDisk)]);
    }

}
