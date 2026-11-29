//! A composed preview and export worker. Both use the same renderer.
use super::{availability::Availability, seconds, ticks};
use crate::{native_player::{EditorSegment, NativePlayer}, theme};
use anyhow::{bail, Context as _, Result};
use cv_core::editor::{frame_number, frame_tick, preview_frame, Id, Project, Source, Span, TICKS_PER_SECOND};
use cv_media::editor::{self, RenderControl};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant, SystemTime},
};

mod meter;

pub(super) use meter::{MINI_WIDTH as MINI_METER_WIDTH, RAIL_WIDTH as MIX_METER_WIDTH};

const PROXY_LENGTH: u64 = 12 * TICKS_PER_SECOND;
const OPENING_PROXY_LENGTH: u64 = 4 * TICKS_PER_SECOND;
const FRAMED_OPENING_PROXY_LENGTH: u64 = 8 * TICKS_PER_SECOND;
const FINAL_SEEK_TAIL: u64 = 2 * TICKS_PER_SECOND;
const PROXY_HANDLE_MS: u64 = 150;
const THUMBNAIL_EDGE: usize = 640;
const THUMBNAIL_CACHE_SIZE: usize = 4;
const THUMBNAIL_SOURCE_LIMIT: usize = 8;
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
mod tests;

pub(super) struct Worker<T> {
    control: Arc<RenderControl>,
    result: Receiver<Result<T>>,
}

impl<T: Send + 'static> Worker<T> {
    fn spawn(ctx: &egui::Context, name: &str, run: impl FnOnce(&RenderControl) -> Result<T> + Send + 'static) -> Result<Self> {
        let control = Arc::new(RenderControl::default());
        let worker_control = Arc::clone(&control);
        let (tx, result) = mpsc::channel();
        let wake = ctx.clone();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            let _ = tx.send(run(&worker_control));
            wake.request_repaint();
        })?;
        Ok(Self { control, result })
    }

    pub(super) fn result(&self) -> Option<Result<T>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("Render worker stopped"))),
        }
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

struct ProxyTask {
    revision: u64,
    cancelled: bool,
    worker: Worker<Arc<EditorSegment>>,
}

impl ProxyTask {
    fn cancel(&mut self) {
        if self.cancelled { return; }
        self.cancelled = true;
        self.worker.control.cancel();
    }
}

type ThumbnailKey = (u64, u64);
type FileIdentity = (u64, SystemTime, Option<SystemTime>);

struct ThumbnailImage {
    pixels: Arc<egui::ColorImage>,
    sources: Option<Vec<(PathBuf, FileIdentity)>>,
}

impl ThumbnailImage {
    fn is_current(&self) -> bool {
        self.sources.as_ref().is_some_and(|sources| sources.iter().all(|(path, identity)| {
            file_identity(path).as_ref() == Some(identity)
        }))
    }

    fn can_cache(&self) -> bool {
        self.sources.is_some() && self.pixels.pixels.len() <= THUMBNAIL_EDGE * THUMBNAIL_EDGE
    }
}

struct ThumbnailTask {
    key: ThumbnailKey,
    result: Receiver<Result<Arc<ThumbnailImage>>>,
    obsolete: bool,
}

fn file_identity(path: &Path) -> Option<FileIdentity> {
    let metadata = File::open(path).ok()?.metadata().ok()?;
    if !metadata.is_file() { return None; }
    Some((metadata.len(), metadata.modified().ok()?, metadata.created().ok()))
}

fn thumbnail_sources(project: &Project, at: u64) -> Option<Vec<(PathBuf, FileIdentity)>> {
    // The direct path reads the active shot. Windows composition can also read
    // visual sources within half a second on either side. Paused frames ignore audio.
    let mut sources = Vec::<(PathBuf, FileIdentity)>::new();
    if at >= project.visual_duration() { return Some(sources); }
    let start = at.saturating_sub(TICKS_PER_SECOND / 2);
    let end = at.saturating_add(TICKS_PER_SECOND / 2);
    let mut shot_start = 0u64;
    for shot in &project.shots {
        if shot_start >= end { break; }
        let shot_end = shot_start.saturating_add(shot.range.len());
        shot_start = shot_end;
        if shot_end <= start { continue; }
        let Source::Asset(id) = shot.source else { continue; };
        let path = &project.asset(id)?.path;
        if sources.iter().any(|(existing, _)| existing == path) { continue; }
        if sources.len() == THUMBNAIL_SOURCE_LIMIT { return None; }
        sources.push((path.clone(), file_identity(path)?));
    }
    Some(sources)
}

fn render_thumbnail(project: &Project, at: u64) -> Result<Arc<ThumbnailImage>> {
    let frame_at = preview_time(project, at);
    let sources = thumbnail_sources(project, frame_at);
    let scale = THUMBNAIL_EDGE as f64 / f64::from(project.canvas.width.max(project.canvas.height).max(1));
    let width = (f64::from(project.canvas.width) * scale).round().max(1.0) as u32;
    let height = (f64::from(project.canvas.height) * scale).round().max(1.0) as u32;
    let image = editor::thumbnail(project, frame_at, width, height)?;
    let pixels = Arc::new(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize], image.as_raw(),
    ));
    Ok(Arc::new(ThumbnailImage { pixels, sources }))
}

fn preview_time(project: &Project, at: u64) -> u64 {
    let fps = project.canvas.fps;
    preview_frame(at, project.duration(), fps).map_or(0, |frame| frame_tick(frame, fps))
}

#[derive(Default)]
pub(super) struct Preview {
    player: Option<NativePlayer>,
    texture: Option<egui::TextureHandle>,
    serial: Option<u64>,
    displayed: Option<(u64, u64)>,
    proxy: Option<Arc<EditorSegment>>,
    next_proxy: Option<Arc<EditorSegment>>,
    task: Option<ProxyTask>,
    thumbnail: Option<ThumbnailTask>,
    thumbnail_cache: VecDeque<(ThumbnailKey, Arc<ThumbnailImage>)>,
    shown: Option<ThumbnailKey>,
    error: Option<String>,
    offline_source: Option<Id>,
    playing: bool,
    mix_peak: [f32; 2],
    wait_seek: Option<(u64, Instant)>,
    next_thumb: Option<Instant>,
}

impl Preview {
    pub(super) fn playing(&self) -> bool { self.playing }

    pub(super) fn preparing(&self, at: u64) -> bool {
        self.playing && self.error.is_none()
            && (self.serial.is_none() || self.proxy.as_ref().is_none_or(|proxy| at >= proxy.span.end))
    }

    pub(super) fn preparation_progress(&self) -> Option<f32> {
        self.task.as_ref().filter(|task| !task.cancelled).map(|task| task.worker.control.progress())
    }

    pub(super) fn playing_frame_time(&self, revision: u64) -> Option<u64> {
        self.displayed.filter(|&(frame_revision, _)| self.playing && frame_revision == revision)
            .map(|(_, at)| at)
    }

    pub(super) fn pause(&mut self) {
        self.playing = false;
        self.mix_peak = [0.0; 2];
        if let Some(task) = &mut self.task { task.cancel(); }
        if let Some(player) = &self.player { player.set_paused(true); }
    }

    pub(super) fn invalidate(&mut self, ctx: &egui::Context) {
        let previous = self.texture.take().zip(self.displayed);
        self.reset();
        if let Some((texture, displayed)) = previous {
            self.texture = Some(texture);
            self.displayed = Some(displayed);
        }
        self.next_thumb = Some(Instant::now() + Duration::from_millis(35));
        ctx.request_repaint_after(Duration::from_millis(35));
    }

    pub(super) fn reset(&mut self) {
        self.pause();
        if let Some(player) = &self.player { player.clear(); }
        self.proxy = None;
        self.next_proxy = None;
        self.texture = None;
        self.displayed = None;
        self.serial = None;
        self.shown = None;
        self.thumbnail_cache.clear();
        if let Some(task) = &mut self.thumbnail { task.obsolete = true; }
        self.error = None;
        self.offline_source = None;
        self.wait_seek = None;
        self.next_thumb = None;
    }

    fn promote_proxy(&mut self) {
        if let Some((next, player)) = self.next_proxy.as_ref().zip(self.player.as_ref()) {
            if player.state().editor_segment_start == Some(next.span.start) {
                self.proxy = self.next_proxy.take();
            }
        }
    }

    fn load_proxy(&mut self, ctx: &egui::Context, proxy: Arc<EditorSegment>, at: u64, paused: bool) {
        let player = self.player.get_or_insert_with(|| NativePlayer::for_editor(ctx.clone()));
        player.load_editor_segment(proxy.clone(), seconds(at), paused);
        self.proxy = Some(proxy);
        self.next_proxy = None;
        self.serial = None;
        self.wait_seek = Some((at, Instant::now()));
    }

    pub(super) fn start(&mut self, ctx: &egui::Context, project: &Project, revision: u64, at: u64) {
        self.playing = true;
        self.mix_peak = [0.0; 2];
        self.error = None;
        self.promote_proxy();
        if let Some((proxy, player)) = self.proxy.as_ref().zip(self.player.as_ref()) {
            if in_span(proxy.span, at, project.duration()) {
                player.seek(seconds(at), true);
                player.set_paused(false);
                self.wait_seek = Some((at, Instant::now()));
                return;
            }
        }
        if let Some(next) = self.next_proxy.take().filter(|segment| in_span(segment.span, at, project.duration())) {
            self.load_proxy(ctx, next, at, false);
            return;
        }
        if let Some(task) = &mut self.task { task.cancel(); }
        if let Some(player) = &self.player { player.clear(); }
        self.proxy = None;
        self.ensure_proxy(ctx, project, revision, at);
    }

    pub(super) fn seek(&mut self, ctx: &egui::Context, project: &Project, _revision: u64, at: u64) {
        self.pause();
        self.error = None;
        self.promote_proxy();
        let target = preview_time(project, at);
        if let Some((proxy, player)) = self.proxy.as_ref().zip(self.player.as_ref()) {
            if in_span(proxy.span, target, project.duration()) {
                player.seek(seconds(target), true);
                self.wait_seek = Some((target, Instant::now()));
                return;
            }
        }
        if let Some(next) = self.next_proxy.take().filter(|segment| in_span(segment.span, target, project.duration())) {
            self.load_proxy(ctx, next, target, true);
            return;
        }
        if let Some(player) = &self.player { player.clear(); }
        self.proxy = None;
        self.serial = None;
        self.next_thumb = Some(Instant::now());
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context, project: &Project, revision: u64, at: &mut u64, availability: &mut Availability) {
        if self.offline_source.is_some_and(|id| !availability.missing(id)) { self.invalidate(ctx); }
        if let Some(task) = &mut self.task {
            if task.revision != revision { task.cancel(); }
        }
        if let Some(result) = self.task.as_ref().and_then(|task| task.worker.result()) {
            let task = self.task.take().unwrap();
            if !task.cancelled && self.playing {
                match result {
                    Ok(next) => {
                        if let Some(player) = self.player.as_ref().filter(|_| self.proxy.is_some()) {
                            player.queue_editor_segment(next.clone());
                            self.next_proxy = Some(next);
                        } else {
                            self.load_proxy(ctx, next, *at, false);
                        }
                    }
                    Err(error) => {
                        self.pause();
                        self.report_error(project, &error, availability);
                    }
                }
            }
        }
        if project.duration() == 0 { return; }
        self.promote_proxy();
        if let Some(player) = self.player.as_ref().filter(|_| self.proxy.is_some()) {
            let state = player.state();
            if let Some(error) = state.error {
                self.pause();
                self.error = Some(format!("Playback: {error}"));
                return;
            }
            if let Some(frame) = player.frame().filter(|frame| self.serial != Some(frame.serial)) {
                let image = egui::ColorImage::from_rgba_premultiplied([frame.width, frame.height], &frame.rgba);
                self.serial = Some(frame.serial);
                self.displayed = Some((revision, ticks(frame.at_seconds)));
                self.set_image(ctx, image);
            }
            if self.playing && state.loaded {
                let current = ticks(state.position).min(project.duration());
                let waiting = self.wait_seek.is_some_and(|(target, since)| {
                    current.abs_diff(target) > TICKS_PER_SECOND / 5 && since.elapsed() < Duration::from_millis(380)
                });
                if !waiting {
                    self.wait_seek = None;
                    self.mix_peak = state.mix_peak;
                    *at = current;
                    if state.ended { self.pause(); }
                }
            }
        }

        if self.playing { self.ensure_proxy(ctx, project, revision, *at); }
        if let Some(result) = self.thumbnail.as_ref().and_then(|task| match task.result.try_recv() {
            Ok(result) => Some(Some(result)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        }) {
            let task = self.thumbnail.take().unwrap();
            if let Some(result) = result.filter(|_| !task.obsolete && self.proxy.is_none() && task.key == (revision, *at)) {
                self.shown = Some(task.key);
                match result {
                    Ok(image) => {
                        self.displayed = Some((revision, preview_time(project, *at)));
                        self.set_image(ctx, Arc::clone(&image.pixels));
                        if !self.playing && image.can_cache() {
                            self.thumbnail_cache.retain(|(key, _)| *key != task.key);
                            if self.thumbnail_cache.len() == THUMBNAIL_CACHE_SIZE { self.thumbnail_cache.pop_front(); }
                            self.thumbnail_cache.push_back((task.key, image));
                        }
                    }
                    Err(error) if self.error.is_none() => self.report_error(project, &error, availability),
                    Err(_) => {}
                }
            }
        }

        if self.proxy.is_none() && self.shown != Some((revision, *at)) && self.thumbnail.is_none() {
            let delay = self.next_thumb.and_then(|t| t.checked_duration_since(Instant::now()));
            if let Some(delay) = delay { ctx.request_repaint_after(delay); }
            else { self.request_thumbnail(ctx, project, revision, *at); }
        }
        if self.playing || self.task.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn report_error(&mut self, project: &Project, error: &anyhow::Error, availability: &mut Availability) {
        let details = format!("{error:#}");
        self.offline_source = None;
        for asset in &project.assets {
            let name = super::filename(&asset.path);
            if details.contains(&name) && !asset.path.is_file() {
                self.offline_source = Some(asset.id);
                availability.mark_offline(asset.id);
                self.error = Some(format!("Media offline · {name}\nChoose Relink beside the project name."));
                return;
            }
        }
        self.error = Some(format!("Preview failed: {details}"));
    }

    fn ensure_proxy(&mut self, ctx: &egui::Context, project: &Project, revision: u64, at: u64) {
        let total = project.duration();
        if total == 0 || self.task.is_some() || self.next_proxy.is_some() { return; }
        let fps = project.canvas.fps;
        let opening = self.proxy.is_none();
        let mut span = if let Some(proxy) = &self.proxy {
            let Some(next) = successor_span(total, proxy.span.end, fps) else { return; };
            next
        } else {
            opening_span(total, at, fps)
        };
        let mut rendered = render_span(span, total, fps);
        let project = project.clone();
        let task = Worker::spawn(ctx, "clipvault-editor-preview", move |control| {
            let aligned = editor::framed_preview_start(&project, rendered.start, rendered.start);
            if frame_tick(frame_number(aligned, fps), fps) == aligned {
                // Keep the proxy on the original project grid when adding lead-in.
                rendered.start = aligned;
            }
            if opening && editor::playback_picture_lead_in(&project, rendered.start) > 3 * TICKS_PER_SECOND / 2 {
                // Leave more playback time to prepare the next exact-phase segment.
                let limit = span.start.saturating_add(FRAMED_OPENING_PROXY_LENGTH);
                let frame = TICKS_PER_SECOND.div_ceil(u64::from(fps));
                span.end = if total.saturating_sub(limit) < frame { total } else { limit };
                rendered.end = render_span(span, total, fps).end;
            }
            let folder = cv_core::paths::data_dir().join("editor-preview");
            fs::create_dir_all(&folder)?;
            let proxy = Arc::new(EditorSegment {
                span, render_start: rendered.start, project_end: total, path: unique_output(&folder, "mp4"),
            });
            if rendered.start == 0 && rendered.end == total {
                editor::render(&project, &proxy.path, control)?;
            } else {
                editor::render_preview_window(&project, rendered, &proxy.path, control)?;
            }
            Ok(proxy)
        });
        match task {
            Ok(worker) => self.task = Some(ProxyTask { revision, cancelled: false, worker }),
            Err(error) => {
                self.pause();
                self.error = Some(format!("Could not start preview: {error}"));
            }
        }
    }

    fn request_thumbnail(&mut self, ctx: &egui::Context, project: &Project, revision: u64, at: u64) {
        self.next_thumb = None;
        let key = (revision, at);
        let cached = if self.playing {
            None
        } else {
            self.thumbnail_cache.iter().position(|(entry, _)| *entry == key)
                .and_then(|index| self.thumbnail_cache.remove(index))
                .map(|(_, image)| image)
        };
        let (tx, result) = mpsc::channel();
        let project = project.clone();
        let wake = ctx.clone();
        let task = std::thread::Builder::new().name("clipvault-editor-frame".into()).spawn(move || {
            let result = match cached.filter(|image| image.is_current()) {
                Some(image) => Ok(image),
                None => render_thumbnail(&project, at),
            };
            let _ = tx.send(result);
            wake.request_repaint();
        });
        match task {
            Ok(_) => self.thumbnail = Some(ThumbnailTask { key, result, obsolete: false }),
            Err(error) => {
                self.shown = Some((revision, at));
                self.error = Some(format!("Could not show frame: {error}"));
            }
        }
    }

    fn set_image(&mut self, ctx: &egui::Context, image: impl Into<egui::ImageData>) {
        if let Some(texture) = &mut self.texture {
            texture.set(image, egui::TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture("clipvault-composed-preview", image, egui::TextureOptions::LINEAR));
        }
    }

    pub(super) fn mix_meter(&self, ui: &Ui, rect: Rect, mini: bool) {
        meter::draw(ui, rect, self.mix_peak, mini);
    }

    pub(super) fn picture(&self, ui: &Ui, rect: Rect, project: &Project, accent: Color32, revision: u64, at: u64) {
        let painter = ui.painter_at(rect);
        let preparing = self.preparing(at);
        let border = if preparing { accent } else { theme::BORDER };
        painter.rect(rect, 5.0, theme::SIDEBAR, Stroke::new(1.0, border), StrokeKind::Inside);
        let source = Vec2::new(project.canvas.width.max(1) as f32, project.canvas.height.max(1) as f32);
        let scale = (rect.width() / source.x).min(rect.height() / source.y);
        let picture = Rect::from_center_size(rect.center(), source * scale);
        super::remember_interaction_rect(ui, "workbench_picture", picture);
        painter.rect_filled(picture, 2.0, Color32::BLACK);
        if let Some(texture) = self.texture.as_ref().filter(|_| project.duration() > 0 && self.error.is_none()) {
            let dimensions = texture.size_vec2();
            let fit = (picture.width() / dimensions.x).min(picture.height() / dimensions.y);
            let bounds = Rect::from_center_size(picture.center(), dimensions * fit);
            painter.image(texture.id(), bounds, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        let message = if let Some(error) = &self.error {
            Some((error.clone(), theme::DANGER))
        } else if preparing {
            None
        } else if project.duration() == 0 {
            Some(("Add media or a title".into(), theme::TEXT_DIM))
        } else if let Some((frame_revision, shown_at)) = self.displayed {
            let fps = project.canvas.fps;
            let target = preview_time(project, at);
            let seeking = if self.proxy.is_some() {
                frame_number(shown_at, fps) != frame_number(target, fps)
            } else { self.shown != Some((revision, at)) };
            if frame_revision != revision {
                Some((format!("Updating frame {}…", frame_number(target, fps) + 1), theme::TEXT))
            } else if !self.playing && seeking {
                Some((format!("Showing frame {}\nSeeking frame {}…",
                    frame_number(shown_at, fps) + 1, frame_number(target, fps) + 1), theme::TEXT))
            } else { None }
        } else {
            let frame = frame_number(preview_time(project, at), project.canvas.fps) + 1;
            Some((format!("Loading frame {frame}…"), theme::TEXT))
        };
        if let Some((message, color)) = message {
            let message = if rect.width() >= 110.0 { message }
                else if rect.width() < 60.0 {
                    if self.error.is_some() { "!".into() } else { "…".into() }
                }
                else if self.error.is_some() { "Error".into() }
                else if project.duration() == 0 { "Empty".into() }
                else { "Loading…".into() };
            let mut text = egui::text::LayoutJob::simple(message, FontId::proportional(13.0), color, (rect.width() - 16.0).max(1.0));
            text.wrap.max_rows = 2;
            text.wrap.break_anywhere = self.error.is_some();
            let galley = painter.layout_job(text);
            let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min;
            let backdrop = Rect::from_min_size(pos, galley.size()).expand(4.0);
            painter.rect_filled(backdrop, 4.0, Color32::from_black_alpha(205));
            painter.galley(pos, galley, color);
        }
    }
}

fn playback_span(total: u64, at: u64, fps: u32) -> Span {
    let frame = TICKS_PER_SECOND.div_ceil(u64::from(fps.max(1)));
    let mut start = at.min(total.saturating_sub(1)) / PROXY_LENGTH * PROXY_LENGTH;
    if total.saturating_sub(start) < frame { start = start.saturating_sub(PROXY_LENGTH); }
    let boundary = start.saturating_add(PROXY_LENGTH);
    let end = if total.saturating_sub(boundary) < frame { total } else { boundary };
    Span { start, end }
}

#[test]
fn preview_keeps_a_subframe_audio_tail_with_the_last_picture() {
    let total = PROXY_LENGTH + TICKS_PER_SECOND / 100;
    for at in [0, PROXY_LENGTH - 1, PROXY_LENGTH, total] {
        assert_eq!(playback_span(total, at, 30), Span { start: 0, end: total });
    }
    assert_eq!(playback_span(3 * PROXY_LENGTH, PROXY_LENGTH, 30), Span { start: PROXY_LENGTH, end: 2 * PROXY_LENGTH });
}

fn in_span(span: Span, at: u64, duration: u64) -> bool {
    at >= span.start && (at < span.end || at == duration && span.end == duration)
}

fn opening_span(total: u64, at: u64, fps: u32) -> Span {
    let frame = TICKS_PER_SECOND.div_ceil(u64::from(fps.max(1)));
    // Whole-second bounds are on the original picture grid at every supported frame rate.
    let mut start = at.min(total.saturating_sub(1)) / TICKS_PER_SECOND * TICKS_PER_SECOND;
    if total.saturating_sub(start) < frame { start = start.saturating_sub(TICKS_PER_SECOND); }
    if total < PROXY_LENGTH + frame {
        // Keep the single proxy for short edits. Only a near-end seek that skips
        // substantial work benefits from rendering a separate, smaller window.
        let skip_prefix = start >= OPENING_PROXY_LENGTH && total.saturating_sub(start) <= FINAL_SEEK_TAIL;
        return Span { start: if skip_prefix { start } else { 0 }, end: total };
    }
    let limit = start.saturating_add(OPENING_PROXY_LENGTH);
    let end = if total.saturating_sub(limit) < frame { total } else { limit };
    Span { start, end }
}

fn successor_span(total: u64, start: u64, fps: u32) -> Option<Span> {
    if start >= total { return None; }
    let mut end = playback_span(total, start, fps).end;
    if end < total && end.saturating_sub(start) < OPENING_PROXY_LENGTH {
        // A short middle segment would leave too little time to render its successor.
        let limit = start.saturating_add(PROXY_LENGTH);
        let frame = TICKS_PER_SECOND.div_ceil(u64::from(fps.max(1)));
        end = if total.saturating_sub(limit) < frame { total } else { limit };
    }
    Some(Span { start, end })
}

/// Decode through both sides of every internal join, away from AAC priming
/// and padding. Keep the rendered picture on the project frame grid.
fn render_span(span: Span, total: u64, fps: u32) -> Span {
    let frames = (u64::from(fps.max(1)) * PROXY_HANDLE_MS).div_ceil(1_000);
    let start = frame_tick(frame_number(span.start, fps).saturating_sub(frames), fps);
    let end = if span.end == total {
        total
    } else {
        frame_tick(frame_number(span.end, fps).saturating_add(frames), fps).min(total)
    };
    Span { start, end }
}

#[derive(Clone)]
pub(super) enum ExportStatus {
    Running(f32, String),
    Saved(PathBuf),
    Cancelled(PathBuf),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Export {
    task: Option<(PathBuf, Worker<()>)>,
    completed: Option<ExportStatus>,
}

impl Export {
    pub(super) fn has_status(&self) -> bool { self.task.is_some() || self.completed.is_some() }

    pub(super) fn idle(&self) -> bool { self.task.is_none() }

    pub(super) fn qa_saved(&mut self, path: PathBuf) { self.completed = Some(ExportStatus::Saved(path)); }

    pub(super) fn clear_result(&mut self) { self.completed = None; }

    pub(super) fn start(&mut self, ctx: &egui::Context, project: Project, destination: PathBuf) -> Result<()> {
        self.completed = None;
        ensure_new(&destination)?;
        let output = destination.clone();
        let worker = Worker::spawn(ctx, "clipvault-editor-export", move |control| {
            editor::render(&project, &output, control)
        })?;
        self.task = Some((destination, worker));
        Ok(())
    }

    pub(super) fn poll(&mut self) {
        if let Some((destination, worker)) = &self.task {
            if let Some(result) = worker.result() {
                self.completed = Some(match result {
                    Ok(()) => ExportStatus::Saved(destination.clone()),
                    Err(error) if error.is::<editor::RenderCancelled>() => ExportStatus::Cancelled(destination.clone()),
                    Err(error) => ExportStatus::Failed(format!("Export: {error:#}")),
                });
                self.task = None;
            }
        }
    }

    pub(super) fn status(&self) -> Option<ExportStatus> {
        if let Some((destination, worker)) = &self.task {
            return Some(ExportStatus::Running(worker.control.progress(), super::filename(destination)));
        }
        self.completed.clone()
    }

    pub(super) fn cancel(&self) {
        if let Some((_, worker)) = &self.task { worker.control.cancel(); }
    }
}

pub(super) fn render_audition(ctx: &egui::Context, project: Project) -> Result<Worker<Arc<EditorSegment>>> {
    Worker::spawn(ctx, "clipvault-editor-audition", move |control| {
        let folder = cv_core::paths::data_dir().join("editor-preview").join("gain-audition");
        fs::create_dir_all(&folder)?;
        let end = project.duration();
        let proxy = Arc::new(EditorSegment {
            span: Span { start: 0, end },
            render_start: 0,
            project_end: end,
            path: unique_output(&folder, "mp4"),
        });
        editor::render(&project, &proxy.path, control)?;
        Ok(proxy)
    })
}

fn unique_output(folder: &Path, ext: &str) -> PathBuf {
    let seq = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    folder.join(format!(".clipvault-editor-{}-{seq}.{ext}", std::process::id()))
}

fn ensure_new(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => bail!("This file already exists. Choose a new filename."),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn create_new(path: &Path, produce: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    ensure_new(path)?;
    let folder = path.parent().context("Choose a destination folder")?;
    let staging = unique_output(folder, path.extension().and_then(|value| value.to_str()).unwrap_or("tmp"));
    ensure_new(&staging)?;
    let result = produce(&staging).and_then(|_| publish_new(&staging, path));
    let _ = fs::remove_file(staging);
    result
}

fn publish_new(staging: &Path, destination: &Path) -> Result<()> {
    if fs::hard_link(staging, destination).is_ok() { return Ok(()); }
    // Some removable drives lack hard links. The exclusive create still protects existing files.
    let mut source = File::open(staging)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(destination)?;
    let copy = io::copy(&mut source, &mut output).and_then(|_| output.sync_all());
    drop(output);
    if copy.is_err() { let _ = fs::remove_file(destination); }
    copy.map(|_| ()).map_err(Into::into)
}
