//! Map a project frame to the picture that is being presented by the source.
//!
//! The original shot and the global project clock define the mapping. A
//! disposable playback window does not introduce a second source trim.
use cv_core::editor::{frame_tick, last_frame, Span, TICKS_PER_SECOND};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeGrid {
    pub step: u64,
    pub scale: u64,
    pub count: usize,
}

impl NativeGrid {
    pub fn tick(self, index: usize) -> u64 {
        let scale = u128::from(self.scale);
        let time = (index as u128 * u128::from(self.step) * u128::from(TICKS_PER_SECOND) + scale / 2) / scale;
        u64::try_from(time).unwrap_or(u64::MAX)
    }

    pub fn at(self, time: u64) -> Option<usize> {
        // Invert the rounded tick conversion. Pictures own [PTS, next PTS).
        // A timestamp displayed on the source grid can round down by 0.5 tick.
        let scale = u128::from(self.scale);
        let numerator = (u128::from(time) + 1) * scale - 1 - scale / 2;
        let divisor = u128::from(self.step) * u128::from(TICKS_PER_SECOND);
        let index = usize::try_from(numerator / divisor).ok()?;
        (index < self.count).then_some(index)
    }

    pub fn needs_conform(self, range: Span, timeline_start: u64, fps: u32) -> bool {
        self.step * u64::from(fps) != self.scale
            || self.at(range.start).is_none_or(|index| self.tick(index) != range.start)
            || first_frame(timeline_start, fps).is_none_or(|frame| frame_tick(frame, fps) != timeline_start)
            || first_frame(timeline_start + range.len(), fps)
                .is_none_or(|frame| frame_tick(frame, fps) != timeline_start + range.len())
    }
}

pub(super) fn first_frame(at: u64, fps: u32) -> Option<u64> {
    if at == 0 { return Some(0); }
    Some(last_frame(at, fps)?.checked_add(1)?)
}

#[derive(Clone, Copy)]
pub(super) struct ShotGrid {
    pub timeline_start: u64,
    pub range: Span,
    pub fps: u32,
}

impl ShotGrid {
    pub fn source_at(self, frame: u64) -> Option<u64> {
        let offset = frame_tick(frame, self.fps).checked_sub(self.timeline_start)?;
        (offset < self.range.len()).then(|| self.range.start + offset)
    }

    /// Match ordinals when an unchanged source run begins on both equal-rate
    /// grids. A difference of two rounded project times may be one tick short
    /// of a rounded source timestamp even though the two belong to the same frame.
    pub fn picture_at(self, native: NativeGrid, frame: u64) -> Option<usize> {
        let time = self.source_at(frame)?;
        if let Some((first_frame, first_picture)) = self.aligned_start(native) {
            let offset = usize::try_from(frame.checked_sub(first_frame)?).ok()?;
            let index = first_picture.checked_add(offset)?;
            if native.tick(index) >= self.range.end {
                return native.at(self.range.end - 1);
            }
            return (index < native.count).then_some(index);
        }
        native.at(time)
    }

    fn aligned_start(self, native: NativeGrid) -> Option<(u64, usize)> {
        if native.step * u64::from(self.fps) != native.scale { return None; }
        let frame = first_frame(self.timeline_start, self.fps)?;
        let index = native.at(self.range.start)?;
        (frame_tick(frame, self.fps) == self.timeline_start && native.tick(index) == self.range.start)
            .then_some((frame, index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_keep_the_picture_at_an_off_grid_trim_and_exclude_source_out() {
        let grid = NativeGrid { step: 1, scale: 25, count: 300 };
        let shot = ShotGrid {
            timeline_start: 15_000_000, range: Span { start: 12_500_000, end: 65_000_000 }, fps: 24,
        };
        let index = |frame| shot.source_at(frame).and_then(|time| grid.at(time));
        assert_eq!((index(35), index(36), index(37), index(38)), (None, Some(31), Some(32), Some(33)));
        assert_eq!((index(161), index(162)), (Some(161), None));

        let split = 22_837_142;
        let left = ShotGrid { range: Span { end: shot.range.start + split - shot.timeline_start, ..shot.range }, ..shot };
        let right = ShotGrid { timeline_start: split, range: Span { start: left.range.end, ..shot.range }, ..shot };
        for frame in 36..162 {
            assert_eq!(left.source_at(frame).or_else(|| right.source_at(frame)), shot.source_at(frame));
        }
    }

    #[test]
    fn aligned_same_rate_preserves_ordinals_after_a_one_frame_lead() {
        let grid = NativeGrid { step: 1, scale: 24, count: 100 };
        let start = frame_tick(1, 24);
        let run = ShotGrid { timeline_start: start, range: Span { start: 0, end: TICKS_PER_SECOND }, fps: 24 };
        assert_eq!(run.source_at(2).and_then(|time| grid.at(time)), Some(0));
        for frame in 1..25 {
            assert_eq!(run.picture_at(grid, frame), Some(frame as usize - 1));
        }
        assert_eq!(run.picture_at(grid, 25), None);
    }

    #[test]
    fn trims_keep_native_boundaries_for_off_grid_starts_and_exclude_source_out() {
        let grid = NativeGrid { step: 1, scale: 24, count: 100 };
        let native_boundary = grid.tick(1);
        let off_grid = ShotGrid {
            timeline_start: 0, range: Span { start: native_boundary - 1, end: TICKS_PER_SECOND }, fps: 24,
        };
        assert_eq!(off_grid.picture_at(grid, 0), Some(0));
        assert_eq!(ShotGrid { range: Span { start: native_boundary, ..off_grid.range }, ..off_grid }
            .picture_at(grid, 0), Some(1));

        let truncated = ShotGrid {
            timeline_start: frame_tick(1, 24), range: Span { start: 0, end: native_boundary }, fps: 24,
        };
        assert_eq!(truncated.picture_at(grid, 2), Some(0));
    }

    #[test]
    fn fractional_native_grid_round_trips_and_repeats_without_drift() {
        for (scale, fps) in [(30_000, 24), (24_000, 30)] {
            let grid = NativeGrid { step: 1001, scale, count: 100_000 };
            for index in 0..grid.count {
                assert_eq!(grid.at(grid.tick(index)), Some(index));
                if index > 0 { assert_eq!(grid.at(grid.tick(index) - 1), Some(index - 1)); }
            }
            assert_eq!(grid.at(grid.tick(grid.count)), None);
            let a = grid.at(frame_tick(30_000, fps)).unwrap();
            let b = grid.at(frame_tick(30_001, fps)).unwrap();
            assert!(b - a <= 2);
        }
    }
}
