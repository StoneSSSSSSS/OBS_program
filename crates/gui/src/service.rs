//! Connection to the background service (auto-reconnecting; starts the
//! service if it isn't running).

use crossbeam_channel::{Receiver, Sender};
use cv_core::ipc::{Event, IpcClient, JobInfo, Meter, Request, Status};
use eframe::egui;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CONNECTION_GRACE: Duration = Duration::from_secs(6);
const LAUNCH_RETRY: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Connecting,
    Reconnecting,
    Offline,
    Connected,
}

impl Connection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting…",
            Self::Reconnecting => "Reconnecting…",
            Self::Offline => "Service offline",
            Self::Connected => "Service connected",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting to the recording service…",
            Self::Reconnecting => "Reconnecting to the recording service…",
            Self::Offline => "Recording service offline. ClipVault will keep trying to connect.",
            Self::Connected => "Connected to the recording service. Waiting for recorder status.",
        }
    }
}

#[derive(Default)]
pub struct Shared {
    pub status: Option<Status>,
    connection: Connection,
    connection_deadline: Option<Instant>,
    pub meters: HashMap<String, f32>,
    pub jobs: HashMap<u64, JobInfo>,
}

impl Shared {
    fn connection_at(&self, now: Instant) -> Connection {
        if self.connection_deadline.is_some_and(|deadline| now >= deadline) {
            Connection::Offline
        } else {
            self.connection
        }
    }

    fn authenticated(&mut self) {
        self.connection = Connection::Connected;
        self.connection_deadline = None;
    }

    fn disconnected(&mut self, now: Instant) {
        self.status = None;
        self.meters.clear();
        self.connection = Connection::Reconnecting;
        self.connection_deadline = Some(now + CONNECTION_GRACE);
    }

    fn connect_failed(&mut self, now: Instant, launched: bool) {
        if self.connection == Connection::Connecting && self.connection_deadline.is_none() {
            if launched {
                self.connection_deadline = Some(now + CONNECTION_GRACE);
            } else {
                self.connection = Connection::Offline;
            }
        }
        if self.connection_at(now) == Connection::Offline {
            self.connection = Connection::Offline;
            self.connection_deadline = None;
        }
    }
}

/// Events the UI cares about beyond status (library refreshes, toasts).
#[derive(Debug, Clone)]
pub enum UiEvent {
    LibraryChanged,
    RecordingsChanged,
    ClipAdded(i64),
    Toast { level: String, message: String },
    JobDone(JobInfo),
}

pub struct Service {
    toast_tx: Sender<UiEvent>,
    pub shared: Arc<Mutex<Shared>>,
    client: Arc<Mutex<Option<Arc<IpcClient>>>>,
    pub events: Receiver<UiEvent>,
}

impl Service {
    #[cfg(test)]
    pub(crate) fn disconnected_for_test() -> Self {
        let (toast_tx, events) = crossbeam_channel::unbounded();
        Self {
            toast_tx,
            shared: Arc::new(Mutex::new(Shared { connection: Connection::Offline, ..Shared::default() })),
            client: Arc::new(Mutex::new(None)),
            events,
        }
    }

    pub fn start(ctx: egui::Context) -> Service {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let client: Arc<Mutex<Option<Arc<IpcClient>>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = crossbeam_channel::unbounded();
        let tx_keep = tx.clone();
        {
            let shared = shared.clone();
            let client = client.clone();
            std::thread::Builder::new()
                .name("service-conn".into())
                .spawn(move || connection_loop(ctx, shared, client, tx))
                .expect("spawn");
        }
        Service { shared, client, events: rx, toast_tx: tx_keep }
    }

    pub fn status(&self) -> Option<Status> {
        self.shared.lock().status.clone()
    }

    pub fn connected(&self) -> bool {
        self.shared.lock().connection == Connection::Connected
    }

    pub fn connection_status(&self) -> (Connection, Option<Status>) {
        let shared = self.shared.lock();
        (shared.connection_at(Instant::now()), shared.status.clone())
    }

    /// Send without waiting (slow operations like restarting the recorder). Errors
    /// come back as toasts.
    pub fn fire(&self, req: Request) {
        let c = self.client.lock().clone();
        let tx = self.toast_tx.clone();
        std::thread::spawn(move || {
            let r = match c {
                Some(c) => c.call(req, Duration::from_secs(180)).map_err(|e| format!("{e:#}")),
                None => Err("Recording service is not connected".into()),
            };
            if let Err(e) = r {
                let _ = tx.send(UiEvent::Toast { level: "error".into(), message: e });
            }
        });
    }

    pub fn call(&self, req: Request) -> Result<serde_json::Value, String> {
        let c = self.client.lock().clone();
        match c {
            Some(c) => c.call(req, Duration::from_secs(20)).map_err(|e| format!("{e:#}")),
            None => Err("Recording service is not connected".into()),
        }
    }
}

fn start_service_process(folder: &Path) -> bool {
    let exe = folder.join(cv_core::paths::SERVICE_EXE);
    if !exe.is_file() {
        return false;
    }
    match std::process::Command::new(&exe).current_dir(folder).spawn() {
        Ok(_) => {
            tracing::info!("started service {}", exe.display());
            true
        }
        Err(error) => {
            tracing::warn!(%error, "could not start service {}", exe.display());
            false
        }
    }
}

fn connection_loop(ctx: egui::Context, shared: Arc<Mutex<Shared>>, client: Arc<Mutex<Option<Arc<IpcClient>>>>, tx: Sender<UiEvent>) {
    let mut last_spawn: Option<Instant> = None;
    loop {
        match IpcClient::connect(Duration::from_secs(2)) {
            Ok((c, events)) => {
                let c = Arc::new(c);
                *client.lock() = Some(c.clone());
                shared.lock().authenticated();
                let _ = tx.send(UiEvent::LibraryChanged);
                ctx.request_repaint();
                while let Ok(ev) = events.recv() {
                    handle(&ctx, &shared, &tx, ev);
                }
                *client.lock() = None;
                shared.lock().disconnected(Instant::now());
                ctx.request_repaint();
            }
            Err(_) => {
                // Keep checking IPC and throttle companion launch attempts as before.
                let launched = if last_spawn.is_none_or(|last| last.elapsed() > LAUNCH_RETRY) {
                    last_spawn = Some(Instant::now());
                    start_service_process(&cv_core::paths::exe_dir())
                } else {
                    false
                };
                let mut shared = shared.lock();
                let previous = shared.connection;
                shared.connect_failed(Instant::now(), launched);
                if shared.connection != previous { ctx.request_repaint(); }
            }
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
}

fn handle(ctx: &egui::Context, shared: &Arc<Mutex<Shared>>, tx: &Sender<UiEvent>, ev: Event) {
    match ev {
        Event::Status { status } => {
            let mut s = shared.lock();
            for j in &status.jobs {
                s.jobs.insert(j.id, j.clone());
            }
            s.status = Some(*status);
        }
        Event::Meters { meters } => {
            let mut s = shared.lock();
            for Meter { name, peak } in meters {
                let e = s.meters.entry(name).or_insert(0.0);
                // Fast attack, slow decay.
                *e = if peak > *e { peak } else { *e * 0.85 + peak * 0.15 };
            }
        }
        Event::Job { job } => {
            let finished = job.state == "done" || job.state == "failed" || job.state == "cancelled";
            shared.lock().jobs.insert(job.id, job.clone());
            if finished {
                let _ = tx.send(UiEvent::JobDone(job));
            }
        }
        Event::ClipAdded { clip_id } => {
            let _ = tx.send(UiEvent::ClipAdded(clip_id));
        }
        Event::LibraryChanged => {
            let _ = tx.send(UiEvent::LibraryChanged);
        }
        Event::RecordingsChanged => {
            let _ = tx.send(UiEvent::RecordingsChanged);
        }
        Event::Toast { level, message } => {
            let _ = tx.send(UiEvent::Toast { level, message });
        }
    }
    ctx.request_repaint();
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn absent_or_failed_recorder_launch_goes_offline() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let now = Instant::now();
        let mut shared = Shared::default();
        assert_eq!(shared.connection_at(now), Connection::Connecting);
        assert!(!start_service_process(directory.path()));
        std::fs::write(directory.path().join(cv_core::paths::SERVICE_EXE), b"not an executable")?;
        let launched = start_service_process(directory.path());
        assert!(!launched);
        shared.connect_failed(now, launched);
        assert_eq!(shared.connection_at(now), Connection::Offline);
        Ok(())
    }

    #[test]
    fn recorder_start_grace_expires_and_later_launches_do_not_hide_offline() {
        let now = Instant::now();
        let mut shared = Shared::default();
        shared.connect_failed(now, true);
        shared.connect_failed(now + Duration::from_secs(2), false);
        let deadline = now + CONNECTION_GRACE;
        assert_eq!(shared.connection_at(deadline - Duration::from_millis(1)), Connection::Connecting);
        assert_eq!(shared.connection_at(deadline), Connection::Offline);
        shared.connect_failed(deadline + LAUNCH_RETRY, true);
        assert_eq!(shared.connection_at(deadline + LAUNCH_RETRY), Connection::Offline);
    }

    #[test]
    fn lost_recorder_link_reconnects_briefly_then_can_recover_from_offline() {
        let now = Instant::now();
        let mut shared = Shared::default();
        shared.authenticated();
        shared.status = Some(Status::default());
        shared.meters.insert("mic".to_owned(), 0.9);
        shared.disconnected(now);
        assert_eq!(shared.connection_at(now), Connection::Reconnecting);
        assert!(shared.status.is_none());
        assert!(shared.meters.is_empty());

        let deadline = now + CONNECTION_GRACE;
        shared.connect_failed(now + Duration::from_secs(1), true);
        assert_eq!(shared.connection_at(deadline - Duration::from_millis(1)), Connection::Reconnecting);
        assert_eq!(shared.connection_at(deadline), Connection::Offline);

        shared.authenticated();
        assert_eq!(shared.connection_at(deadline), Connection::Connected);
        assert!(shared.status.is_none(), "authentication alone is not recorder readiness");
    }
}
