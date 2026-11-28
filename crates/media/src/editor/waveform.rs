//! Small, in-memory amplitude summaries for standalone Editor audio assets.

use super::{fades::NativePcm, Apartment};
use crate::mf;
use anyhow::{ensure, Context, Result};
use cv_core::editor::{AudioFade, Span, TICKS_PER_SECOND};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const TARGET_BINS_PER_SECOND: u32 = 200;
const MAX_BINS: u32 = 65_536;
const GROUP_SIZE: usize = 32;
const DECODE_BUDGET: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Default)]
struct Peak {
    frame: u32,
    level: u16,
}

pub struct AudioWaveform {
    sample_rate: u32,
    bin_frames: u32,
    bins: Vec<Peak>,
    groups: Vec<Peak>,
}

impl AudioWaveform {
    fn new(sample_rate: u32, frames: u32) -> Self {
        let bin_frames = (sample_rate / TARGET_BINS_PER_SECOND).max(frames.div_ceil(MAX_BINS)).max(1);
        Self {
            sample_rate,
            bin_frames,
            bins: vec![Peak::default(); frames.div_ceil(bin_frames) as usize],
            groups: Vec::new(),
        }
    }

    fn frame_at_or_after(&self, tick: u64) -> u32 {
        let rate = u128::from(self.sample_rate);
        let frame = (u128::from(tick) * rate).saturating_sub(rate / 2).div_ceil(u128::from(TICKS_PER_SECOND));
        frame.min(u128::from(u32::MAX)) as u32
    }

    fn tick_at(&self, frame: u32) -> u64 {
        let rate = u64::from(self.sample_rate);
        (u64::from(frame) * TICKS_PER_SECOND + rate / 2) / rate
    }

    fn add(&mut self, frame: u32, level: u16) {
        let bin = &mut self.bins[(frame / self.bin_frames) as usize];
        if level > bin.level {
            *bin = Peak { frame, level };
        }
    }

    fn summarize(&mut self) {
        self.groups = self.bins.chunks(GROUP_SIZE)
            .map(|bins| bins.iter().copied().max_by_key(|peak| peak.level).unwrap_or_default())
            .collect();
    }

    /// Linear peak amplitude in a half-open source interval. Keep the frame of
    /// each peak so a hard trim can't expose an impulse from outside the cut.
    pub fn peak(&self, source: Span, fade: Option<AudioFade>) -> f32 {
        let from = self.frame_at_or_after(source.start);
        let to = self.frame_at_or_after(source.end);
        if from >= to {
            return 0.0;
        }
        let first = (from / self.bin_frames) as usize;
        let last = ((to - 1) / self.bin_frames) as usize;
        let unshaped = fade.is_none_or(|fade| fade.gain_at(source.start) == 1.0 && fade.gain_at(source.end) == 1.0);
        let mut amplitude = 0.0_f32;
        let mut bin = first;
        while bin <= last && bin < self.bins.len() {
            // Use a precomputed maximum only across complete groups with no fade slope.
            let full_group = unshaped && bin > first && bin % GROUP_SIZE == 0
                && bin + GROUP_SIZE <= last && bin + GROUP_SIZE <= self.bins.len();
            let peak = if full_group {
                self.groups[bin / GROUP_SIZE]
            } else {
                self.bins[bin]
            };
            if peak.frame >= from && peak.frame < to {
                let fade_gain = fade.map_or(1.0, |fade| fade.gain_at(self.tick_at(peak.frame))) as f32;
                amplitude = amplitude.max(f32::from(peak.level) * fade_gain);
            }
            bin += if full_group { GROUP_SIZE } else { 1 };
        }
        amplitude / 32768.0
    }
}

/// Decode the same source stream used by the Editor fade renderer. Call from a
/// worker, with a cancel flag set when the caller leaves or replaces the edit.
pub fn measure(path: &Path, duration: u64, cancelled: &AtomicBool) -> Result<AudioWaveform> {
    ensure!(duration > 0, "Audio source has no duration");
    let started = Instant::now();
    let check = || -> Result<()> {
        ensure!(!cancelled.load(Ordering::Relaxed), "Audio waveform analysis cancelled");
        ensure!(started.elapsed() < DECODE_BUDGET, "Audio waveform analysis timed out");
        Ok(())
    };

    check()?;
    let _apartment = Apartment::enter()?;
    mf::startup();
    let pcm = NativePcm::open(path, 0, 0)?.context("No readable audio stream")?;
    let format = pcm.format;
    let block = format.block();
    let frames = (u128::from(duration) * u128::from(format.rate)).div_ceil(u128::from(TICKS_PER_SECOND));
    let frames = u32::try_from(frames).context("Audio source exceeds the waveform frame count limit")?;
    let end = i64::from(frames);
    let mut wave = AudioWaveform::new(format.rate, frames);
    let mut position = 0_i64;
    let mut read_frames = false;
    let mut stalled = 0;
    while position < end {
        check()?;
        let packet = pcm.read()?;
        let previous = position;
        if let Some(sample) = packet.sample {
            let mut start = packet.at;
            if start.abs_diff(position) <= 1 {
                start = position;
            }
            if start >= end {
                break;
            }
            let data = format.bytes(&sample)?;
            let stop = (start + (data.len() / block) as i64).min(end);
            if stop > position {
                let first = start.max(position);
                let left = (first - start) as usize * block;
                let right = (stop - start) as usize * block;
                for (index, frame) in data[left..right].chunks_exact(block).enumerate() {
                    let level = format.samples(frame).map(i16::unsigned_abs).max().unwrap_or_default();
                    wave.add(first as u32 + index as u32, level);
                }
                position = stop;
                read_frames = true;
            }
        }
        if packet.eof {
            break;
        }
        stalled = if position > previous { 0 } else { stalled + 1 };
        ensure!(stalled < 256, "Audio decoder stopped advancing");
    }
    check()?;
    ensure!(read_frames, "No audio samples decoded");
    wave.summarize();
    Ok(wave)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufWriter, Write};

    fn write_wave(path: &Path, frames: u32, value: impl Fn(u32) -> [i16; 2]) -> Result<()> {
        let mut out = BufWriter::new(std::fs::File::create(path)?);
        let bytes = frames * 4;
        out.write_all(b"RIFF")?;
        out.write_all(&(36 + bytes).to_le_bytes())?;
        out.write_all(b"WAVEfmt ")?;
        out.write_all(&16u32.to_le_bytes())?;
        for value in [1u16, 2] { out.write_all(&value.to_le_bytes())?; }
        for value in [48_000u32, 192_000] { out.write_all(&value.to_le_bytes())?; }
        for value in [4u16, 16] { out.write_all(&value.to_le_bytes())?; }
        out.write_all(b"data")?;
        out.write_all(&bytes.to_le_bytes())?;
        for frame in 0..frames {
            for channel in value(frame) {
                out.write_all(&channel.to_le_bytes())?;
            }
        }
        out.flush()?;
        Ok(())
    }

    #[test]
    fn real_stereo_pcm_retains_transients_and_the_partial_last_bin() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let input = folder.path().join("Synthetic stereo waveform.wav");
        let frames = 16 * 48_000 + 4;
        write_wave(&input, frames, |frame| match frame {
            1200 => [0, -32768],
            60_000 => [16384, 0],
            f if f == frames - 1 => [8192, 0],
            _ => [0, 0],
        })?;
        let duration = (u64::from(frames) * TICKS_PER_SECOND).div_ceil(48_000);
        let start = Instant::now();
        let waveform = measure(&input, duration, &AtomicBool::new(false))?;
        let bytes = (waveform.bins.capacity() + waveform.groups.capacity()) * std::mem::size_of::<Peak>();
        eprintln!("Waveform 16s stereo WAV: {:?}, {} bytes of peak storage", start.elapsed(), bytes);
        assert_eq!(waveform.peak(Span { start: 0, end: 250_000 }, None), 0.0);
        assert_eq!(waveform.peak(Span { start: 250_000, end: 251_000 }, None), 1.0);
        assert_eq!(waveform.peak(Span { start: 12_500_000, end: 12_501_000 }, None), 0.5);
        assert_eq!(waveform.peak(Span { start: 16 * TICKS_PER_SECOND, end: duration }, None), 0.25);
        assert!(bytes < 27_000);
        assert_eq!(std::fs::read_dir(folder.path())?.count(), 1, "analysis must stay in memory");
        Ok(())
    }

    #[test]
    fn short_missing_malformed_and_cancelled_input_have_safe_outcomes() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let input = folder.path().join("Synthetic short waveform.wav");
        let frames = 48;
        write_wave(&input, frames, |_| [16384, 0])?;
        let span = Span { start: 0, end: 10_000 };
        let stopped = AtomicBool::new(true);
        assert!(measure(&input, span.end, &stopped).is_err());
        let active = AtomicBool::new(false);
        assert_eq!(measure(&input, span.end, &active)?.peak(span, None), 0.5);
        let missing = folder.path().join("Missing.wav");
        assert!(measure(&missing, span.end, &active).is_err());
        let malformed = folder.path().join("Malformed.wav");
        std::fs::write(&malformed, b"This file contains no PCM.")?;
        assert!(measure(&malformed, span.end, &active).is_err());
        Ok(())
    }

    #[test]
    fn shared_reader_preserves_native_fade_and_exact_trim() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let input = folder.path().join("Synthetic constant stereo.wav");
        let output = folder.path().join("Faded trimmed stereo.wav");
        write_wave(&input, 48_000, |_| [16000, -8000])?;
        let _apartment = Apartment::enter()?;
        let fade = AudioFade::for_range(Span { start: 0, end: TICKS_PER_SECOND }, 4_000_000, 4_000_000)?.unwrap();
        let range = Span { start: 2_000_000, end: 8_000_000 };
        assert!(super::super::fades::stage(
            &input, false, range, fade, &output, &super::super::RenderControl::default(),
        )?.is_some());
        let wave = std::fs::read(output)?;
        assert_eq!(wave.len(), 44 + 28_800 * 4);
        let frame = |i: usize| {
            let start: usize = 44 + i * 4;
            (
                i16::from_le_bytes(wave[start..start + 2].try_into().unwrap()),
                i16::from_le_bytes(wave[start + 2..start + 4].try_into().unwrap()),
            )
        };
        assert_eq!(frame(0), (8000, -4000));
        assert_eq!(frame(14400), (16000, -8000));
        assert_eq!(frame(28799), (8001, -4000));
        Ok(())
    }

    #[test]
    #[ignore = "requires a synthetic compressed audio fixture supplied by the test caller"]
    fn compressed_source_decodes_at_its_native_timestamp() -> Result<()> {
        let path = std::env::var_os("CLIPVAULT_TEST_WAVEFORM_AUDIO").context("Provide the synthetic compressed pulse file")?;
        let path = Path::new(&path);
        let info = super::super::probe(path)?;
        let waveform = measure(path, info.duration, &AtomicBool::new(false))?;
        assert!(waveform.peak(Span { start: 0, end: 2_000_000 }, None) < 0.05);
        assert!(waveform.peak(Span { start: 2_000_000, end: 3_500_000 }, None) > 0.25);
        assert!(waveform.peak(Span { start: 6_000_000, end: 9_000_000 }, None) < 0.05);
        Ok(())
    }

    #[test]
    fn peak_times_remain_half_open_and_follow_the_original_fade_anchor() {
        let mut wave = AudioWaveform::new(48_000, 48_000);
        wave.add(12_001, 32_768);
        wave.add(36_000, 16_384);
        wave.summarize();
        let hit = wave.tick_at(12_001);
        // Use exact sample boundaries in ticks.
        let cut = wave.tick_at(12_000);
        assert_eq!(wave.peak(Span { start: 0, end: cut }, None), 0.0);
        assert_eq!(wave.peak(Span { start: cut, end: hit + 1 }, None), 1.0);
        assert_eq!(wave.peak(Span { start: hit + 1, end: 5_000_000 }, None), 0.0);

        let fade = AudioFade::for_range(Span { start: 0, end: TICKS_PER_SECOND }, 5_000_000, 5_000_000).unwrap();
        let amplitude = wave.peak(Span { start: cut, end: 5_000_000 }, fade);
        assert!((amplitude - 0.5).abs() < 0.001);
        assert_eq!(wave.peak(Span { start: 5_000_000, end: TICKS_PER_SECOND }, fade), 0.25);
        assert_eq!(wave.peak(Span { start: 0, end: TICKS_PER_SECOND }, None), 1.0);
    }
}
