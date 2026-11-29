//! Editor-only waveform loading and rendering. No decode or media I/O runs on the UI thread.

use super::{Item, Window};
use crate::theme;
use cv_core::editor::Span;
use cv_media::editor::waveform::{self, AudioWaveform};
use eframe::egui::{self, Color32, Mesh, Painter, Pos2, Rect};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

const CACHE_LIMIT: usize = 24;

#[derive(PartialEq, Eq)]
struct Source {
    path: PathBuf,
    duration: u64,
}

impl Source {
    fn matches(&self, path: &Path, duration: u64) -> bool {
        self.path == path && self.duration == duration
    }
}

struct Entry {
    source: Source,
    wave: Option<AudioWaveform>,
    seen: u64,
}

struct Job {
    source: Source,
    cancel: Arc<AtomicBool>,
    result: Receiver<Option<AudioWaveform>>,
}

#[derive(Default)]
pub(super) struct Waves {
    cache: Vec<Entry>,
    active: Option<Job>,
    candidate: Option<Source>,
    frame: u64,
}

pub(super) enum WaveStatus<'a> {
    Loading,
    Unavailable,
    Ready(&'a AudioWaveform),
}

impl Waves {
    pub(super) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        self.candidate = None;
        let Some(job) = self.active.take() else { return };
        let wave = match job.result.try_recv() {
            Ok(wave) => wave,
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => {
                self.active = Some(job);
                return;
            }
        };
        if !job.cancel.load(Ordering::Relaxed) {
            self.cache.push(Entry { source: job.source, wave, seen: self.frame.wrapping_sub(1) });
        }
    }

    pub(super) fn visible(&mut self, path: &Path, duration: u64) -> Option<&AudioWaveform> {
        match self.status(path, duration) {
            WaveStatus::Ready(wave) => Some(wave),
            WaveStatus::Loading | WaveStatus::Unavailable => None,
        }
    }

    pub(super) fn status(&mut self, path: &Path, duration: u64) -> WaveStatus<'_> {
        if let Some(index) = self.cache.iter().position(|entry| entry.source.matches(path, duration)) {
            let entry = &mut self.cache[index];
            entry.seen = self.frame;
            return entry.wave.as_ref().map_or(WaveStatus::Unavailable, WaveStatus::Ready);
        }
        if self.candidate.is_none() && self.active.is_none() {
            self.candidate = Some(Source { path: path.to_owned(), duration });
        }
        WaveStatus::Loading
    }

    pub(super) fn schedule(&mut self, ctx: &egui::Context) {
        let Some(source) = self.candidate.take() else { return };
        if self.cache.len() >= CACHE_LIMIT {
            let oldest = self.cache.iter().enumerate().filter(|(_, entry)| entry.seen != self.frame)
                .min_by_key(|(_, entry)| entry.seen).map(|(index, _)| index);
            let Some(index) = oldest else { return };
            self.cache.remove(index);
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let path = source.path.clone();
        let duration = source.duration;
        let wake = ctx.clone();
        let (send, result) = mpsc::sync_channel(1);
        let task = std::thread::Builder::new().name("clipvault-editor-waveform".into()).spawn(move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            let wave = waveform::measure(&path, duration, &stop).map_err(|error| {
                if !stop.load(Ordering::Relaxed) {
                    tracing::debug!(path = %path.display(), %error, "Editor waveform unavailable");
                }
            }).ok();
            let _ = send.send(wave);
            wake.request_repaint();
        });
        match task {
            Ok(_) => self.active = Some(Job { source, cancel, result }),
            Err(error) => {
                tracing::debug!(%error, "Could not start Editor waveform worker");
                self.cache.push(Entry { source, wave: None, seen: self.frame });
            }
        }
    }

    pub(super) fn suspend(&mut self) {
        self.candidate = None;
        if let Some(job) = &self.active {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn clear(&mut self) {
        self.suspend();
        self.cache.clear();
    }
}

impl Drop for Waves {
    fn drop(&mut self) {
        self.suspend();
    }
}

fn source_span(item: &Item, project_start: u64, project_end: u64) -> Span {
    let start = item.range.start.saturating_add(project_start.saturating_sub(item.at)).min(item.range.end);
    let end = item.range.start.saturating_add(project_end.saturating_sub(item.at)).min(item.range.end);
    Span { start, end }
}

pub(super) fn paint(
    painter: &Painter,
    rect: Rect,
    axis: Rect,
    window: Window,
    item: &Item,
    waveform: &AudioWaveform,
    selected: bool,
) {
    let body = Rect::from_min_max(
        Pos2::new(rect.left() + 1.0, rect.top() + if rect.width() >= 14.0 { 15.0 } else { 2.0 }),
        Pos2::new(rect.right() - 1.0, rect.bottom() - 2.0),
    );
    paint_columns(painter, body, rect, axis, window, item, waveform, selected, 512);
}

pub(super) fn paint_detail(
    painter: &Painter,
    area: Rect,
    window: Window,
    item: &Item,
    waveform: &AudioWaveform,
) {
    paint_columns(painter, area, area, area, window, item, waveform, true, 1024);
}

fn paint_columns(
    painter: &Painter,
    body: Rect,
    clip: Rect,
    axis: Rect,
    window: Window,
    item: &Item,
    waveform: &AudioWaveform,
    selected: bool,
    max_columns: usize,
) {
    let Some(sound) = item.audio else { return };
    if !body.is_positive() {
        return;
    }
    let columns = (body.width() / 2.0).ceil().clamp(1.0, max_columns as f32) as usize;
    let step = body.width() / columns as f32;
    let middle = body.center().y;
    let half_height = body.height() * 0.5;
    let color = if selected { theme::TEXT } else { theme::TEXT_DIM };
    let mut mesh = Mesh::default();
    mesh.add_colored_rect(
        Rect::from_min_max(Pos2::new(body.left(), middle - 0.3), Pos2::new(body.right(), middle + 0.3)),
        Color32::from_gray(111),
    );
    // Query by project time before applying the clip's source trim. At the
    // edges use the full column interval so an impulse at the cut stays visible.
    let mut from = window.tick(axis, clip.left());
    for column in 0..columns {
        let left = body.left() + column as f32 * step;
        let right = left + step;
        let to = window.tick(axis, if column + 1 == columns { clip.right() } else { right });
        let source = source_span(item, from, to);
        let amplitude = (waveform.peak(source, sound.fade) * sound.gain as f32).clamp(0.0, 1.0);
        if amplitude > 0.0 {
            // Square root keeps quiet accents legible in the short lane.
            let height = amplitude.sqrt() * half_height;
            mesh.add_colored_rect(
                Rect::from_min_max(Pos2::new(left, middle - height), Pos2::new(right - step * 0.22, middle + height)),
                color,
            );
        }
        from = to;
    }
    painter.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use super::super::super::{Selection, Workbench};
    use cv_core::editor::{AssetInfo, AssetKind, AudioFade, SoundRole, TICKS_PER_SECOND};
    use std::io::{BufWriter, Write};

    pub(in crate::views::workbench::timeline) fn pulse_fixture(path: &Path) -> anyhow::Result<()> {
        let mut file = BufWriter::new(std::fs::File::create(path)?);
        let size = 2 * 48_000 * 2u32;
        file.write_all(b"RIFF")?;
        file.write_all(&(size + 36).to_le_bytes())?;
        file.write_all(b"WAVEfmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        for value in [1u16, 1] { file.write_all(&value.to_le_bytes())?; }
        for value in [48_000u32, 96_000] { file.write_all(&value.to_le_bytes())?; }
        for value in [2u16, 16] { file.write_all(&value.to_le_bytes())?; }
        file.write_all(b"data")?;
        file.write_all(&size.to_le_bytes())?;
        for frame in 0..96_000 {
            let value = if [12_000, 60_000].contains(&frame) { i16::MAX } else { 0 };
            file.write_all(&value.to_le_bytes())?;
        }
        file.flush()?;
        Ok(())
    }

    #[test]
    fn actual_board_paints_selected_overlapping_and_trimmed_occurrences() -> anyhow::Result<()> {
        const SECOND: u64 = TICKS_PER_SECOND;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Synthetic impulses.wav");
        pulse_fixture(&path)?;
        let info = AssetInfo { kind: AssetKind::Audio, duration: 2 * SECOND, fps_milli: None, width: 0, height: 0 };
        let mut editor = Workbench::default();
        let project = &mut editor.history.project;
        let asset = project.import(path, info)?;
        project.add_sound(asset, SoundRole::Music, 0)?;
        let selected = project.add_sound(asset, SoundRole::Music, SECOND / 2)?;
        let short = &mut project.sounds[1];
        short.range = Span { start: SECOND, end: SECOND * 3 / 2 };
        short.gain = 0.5;
        short.audio_fade = AudioFade::for_range(short.range, SECOND / 2, 0)?;
        editor.selected = Some(Selection::Sound(selected));
        let ctx = egui::Context::default();
        let (wake, repaints) = mpsc::sync_channel(1);
        ctx.set_request_repaint_callback(move |_| { let _ = wake.try_send(()); });
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(810.0, 450.0));
        let render = |editor: &mut Workbench| {
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| editor.board(ui, 2 * SECOND, Color32::WHITE));
            output.textures_delta.clear();
            output
        };
        render(&mut editor);
        assert!(editor.timeline.waves.active.is_some(), "the first paint queues an asynchronous decode");
        assert!(editor.timeline.waves.cache.is_empty());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        let output = loop {
            let output = render(&mut editor);
            if editor.timeline.waves.active.is_none() {
                break output;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!remaining.is_zero(), "synthetic decode did not notify the board within 45 seconds");
            // The real window sleeps until the background decoder asks to repaint.
            let _ = repaints.recv_timeout(remaining.min(std::time::Duration::from_millis(250)));
        };
        let drawn: Vec<_> = output.shapes.iter().filter_map(|shape| {
            let egui::Shape::Mesh(mesh) = &shape.shape else { return None };
            (mesh.vertices.first()?.color == Color32::from_gray(111)).then_some(mesh.as_ref())
        }).collect();
        assert_eq!(drawn.len(), 2, "both overlapping occurrences get their own waveform");
        let positions = |mesh: &Mesh| {
            let from = mesh.vertices[0].pos.x;
            let width = mesh.vertices[1].pos.x - from;
            mesh.vertices[4..].chunks_exact(4).map(|bar| {
                let center = (bar[0].pos.x + bar[1].pos.x) * 0.5;
                ((center - from) / width, (bar[2].pos.y - bar[0].pos.y).abs())
            }).collect::<Vec<_>>()
        };
        let whole = positions(drawn[0]);
        let trimmed = positions(drawn[1]);
        assert_eq!(whole.len(), 2);
        assert!((whole[0].0 - 0.125).abs() < 0.01, "{whole:?}");
        assert!((whole[1].0 - 0.625).abs() < 0.01, "{whole:?}");
        assert_eq!(trimmed.len(), 1, "the earlier impulse is outside the source trim");
        assert!((trimmed[0].0 - 0.5).abs() < 0.02, "{trimmed:?}");
        assert!((trimmed[0].1 / whole[0].1 - 0.5).abs() < 0.02, "sqrt peak after gain and fade");
        assert!(drawn[1].vertices[0].pos.y > drawn[0].vertices[0].pos.y, "overlap uses a separate row");
        assert_eq!(drawn[0].vertices[4].color, theme::TEXT_DIM);
        assert_eq!(drawn[1].vertices[4].color, theme::TEXT);
        assert_eq!(editor.timeline.waves.cache.len(), 1, "the two uses share one decode");
        assert!(editor.timeline.waves.active.is_none());
        Ok(())
    }

    #[test]
    fn cancelling_a_job_drops_its_completion_and_preserves_cached_results() {
        let mut waves = Waves::default();
        let path = Path::new("repeated.wav");
        waves.visible(path, 10000);
        waves.visible(path, 10000);
        assert!(waves.candidate.as_ref().unwrap().matches(path, 10000));
        let (send, result) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        waves.active = Some(Job { source: waves.candidate.take().unwrap(), cancel: Arc::clone(&cancel), result });
        waves.cache.push(Entry { source: Source { path: "cached.wav".into(), duration: 1000 }, wave: None, seen: 0 });
        waves.suspend();
        assert!(cancel.load(Ordering::Relaxed));
        send.send(None).unwrap();
        waves.begin_frame();
        assert!(waves.active.is_none());
        assert_eq!(waves.cache.len(), 1);
        assert_eq!(waves.cache[0].source.path, Path::new("cached.wav"));
    }
}
