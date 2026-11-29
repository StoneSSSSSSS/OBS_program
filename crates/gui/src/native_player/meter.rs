//! Stereo peak levels from the PCM actually submitted to WASAPI.

use cv_media::audioread::OUT_RATE;
use std::collections::VecDeque;

const WINDOW_FRAMES: usize = OUT_RATE as usize / 100;

#[derive(Default)]
pub(super) struct OutputMeter {
    submitted: u64,
    // Keep the short windows still queued at the endpoint, with their end frames.
    pending: VecDeque<(u64, [f32; 2])>,
    peak: [f32; 2],
}

impl OutputMeter {
    pub(super) fn submit(&mut self, pcm: &[f32]) {
        for window in pcm.chunks(WINDOW_FRAMES * 2) {
            let mut peak = [0.0_f32; 2];
            for frame in window.chunks_exact(2) {
                peak[0] = peak[0].max(frame[0].abs());
                peak[1] = peak[1].max(frame[1].abs());
            }
            self.submitted += (window.len() / 2) as u64;
            self.pending.push_back((self.submitted, peak));
        }
    }

    pub(super) fn audible_peak(&mut self, padding: u32) -> [f32; 2] {
        if padding == 0 {
            // An empty endpoint is silent, including after a playback underrun.
            self.clear();
        } else {
            let played = self.submitted.saturating_sub(u64::from(padding));
            while self.pending.front().is_some_and(|&(end, _)| end <= played) {
                self.peak = self.pending.pop_front().unwrap().1;
            }
        }
        self.peak
    }

    pub(super) fn clear(&mut self) {
        self.submitted = 0;
        self.pending.clear();
        self.peak = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_reports_played_stereo_windows_and_releases_to_true_silence() {
        let mut meter = OutputMeter::default();
        let n = WINDOW_FRAMES as u32;
        meter.submit(&[-0.25, 0.125].repeat(WINDOW_FRAMES));
        meter.submit(&[0.0; WINDOW_FRAMES * 2]);
        meter.submit(&[1.0, -0.5].repeat(WINDOW_FRAMES));
        assert_eq!(meter.audible_peak(3 * n), [0.0; 2], "queued peaks are not audible");
        assert_eq!(meter.audible_peak(2 * n + 1), [0.0; 2]);
        assert_eq!(meter.audible_peak(2 * n), [0.25, 0.125]);
        assert_eq!(meter.audible_peak(n), [0.0; 2], "silence has no peak hold");
        meter.submit(&[0.0; WINDOW_FRAMES * 2]);
        assert_eq!(meter.audible_peak(n), [1.0, 0.5]);
        assert_eq!(meter.audible_peak(0), [0.0; 2], "a drained endpoint is silent");
    }

    #[test]
    fn meter_flush_discards_both_played_and_queued_audio() {
        let mut meter = OutputMeter::default();
        let n = WINDOW_FRAMES as u32;
        meter.submit(&[0.5, -0.9].repeat(2 * WINDOW_FRAMES));
        assert_eq!(meter.audible_peak(n), [0.5, 0.9]);
        meter.clear();
        meter.submit(&[0.0; WINDOW_FRAMES * 2]);
        assert_eq!(meter.audible_peak(n), [0.0; 2]);
        meter.submit(&[0.0, -0.25].repeat(WINDOW_FRAMES));
        assert_eq!(meter.audible_peak(n), [0.0; 2]);
        meter.submit(&[0.0; WINDOW_FRAMES * 2]);
        assert_eq!(meter.audible_peak(n), [0.0, 0.25]);
    }
}
