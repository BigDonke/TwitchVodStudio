//! Job queue. Jobs run up to a set number at a time, each on its own thread,
//! because the pipeline future is not provably `Send`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use tvs_core::clip::ClipProgress;
use tvs_core::download::VodProgress;
use tvs_core::pipeline::{self, Job, JobOptions, Outputs, Stage, Target};
use tvs_core::{util, Gql};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::rate::{Rate, Unit};

#[derive(Clone, PartialEq)]
pub enum Status {
    Queued,
    /// Looking up a link from a list before it can run.
    Preparing,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

impl Status {
    pub fn finished(&self) -> bool {
        matches!(self, Status::Done | Status::Failed(_) | Status::Cancelled)
    }
}

/// One progress row of a job.
pub struct StageView {
    pub label: String,
    pub frac: f32,
    pub detail: String,
    pub rate: Option<Rate>,
    pub done: bool,
}

pub enum Pending {
    Ready(Job),
    /// Added from a list. Looked up and given a quality when its turn comes.
    Link(Target, JobOptions),
}

pub struct JobEntry {
    /// Stable across removals, the workers look jobs up by it.
    pub id: u64,
    pub title: String,
    pub status: Status,
    /// Progress per stage, in pipeline order.
    pub stages: BTreeMap<u8, StageView>,
    pub warnings: Vec<String>,
    pub outputs: Option<Outputs>,
    pub output_dir: PathBuf,
    pub cancel: CancellationToken,
    pending: Option<Pending>,
}

pub type Jobs = Arc<Mutex<Vec<JobEntry>>>;

pub struct Queue {
    pub jobs: Jobs,
    tx: mpsc::UnboundedSender<u64>,
    next_id: u64,
    limit: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl Queue {
    pub fn start(rt: &tokio::runtime::Runtime, gql: Gql, ctx: egui::Context) -> Self {
        let jobs: Jobs = Arc::default();
        let (tx, rx) = mpsc::unbounded_channel();
        let limit = Arc::new(AtomicUsize::new(1));
        let notify = Arc::new(Notify::new());
        rt.spawn(dispatch(rt.handle().clone(), gql, jobs.clone(), rx, ctx, limit.clone(), notify.clone()));
        Self { jobs, tx, next_id: 0, limit, notify }
    }

    pub fn add(&mut self, title: String, output_dir: PathBuf, pending: Pending) {
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.lock().unwrap().push(JobEntry {
            id,
            title,
            status: Status::Queued,
            stages: BTreeMap::new(),
            warnings: Vec::new(),
            outputs: None,
            output_dir,
            cancel: CancellationToken::new(),
            pending: Some(pending),
        });
        let _ = self.tx.send(id);
    }

    pub fn set_limit(&self, n: usize) {
        if self.limit.swap(n.max(1), Ordering::Relaxed) != n.max(1) {
            self.notify.notify_one();
        }
    }
}

/// Starts queued jobs in order while fewer than `limit` are running.
async fn dispatch(
    handle: tokio::runtime::Handle,
    gql: Gql,
    jobs: Jobs,
    mut rx: mpsc::UnboundedReceiver<u64>,
    ctx: egui::Context,
    limit: Arc<AtomicUsize>,
    notify: Arc<Notify>,
) {
    let running = Arc::new(AtomicUsize::new(0));
    while let Some(id) = rx.recv().await {
        // notify_one keeps a permit when nobody waits, so a finish between the check and the wait is not lost
        while running.load(Ordering::Relaxed) >= limit.load(Ordering::Relaxed) {
            notify.notified().await;
        }
        running.fetch_add(1, Ordering::Relaxed);
        let (h, g, j, c, r, n) = (handle.clone(), gql.clone(), jobs.clone(), ctx.clone(), running.clone(), notify.clone());
        std::thread::spawn(move || {
            h.block_on(run_one(g, j, id, c.clone()));
            r.fetch_sub(1, Ordering::Relaxed);
            n.notify_one();
            c.request_repaint();
        });
    }
}

fn with_entry(jobs: &Jobs, id: u64, f: impl FnOnce(&mut JobEntry)) {
    if let Some(e) = jobs.lock().unwrap().iter_mut().find(|e| e.id == id) {
        f(e);
    }
}

async fn run_one(gql: Gql, jobs: Jobs, id: u64, ctx: egui::Context) {
    let taken = {
        let mut j = jobs.lock().unwrap();
        // Removed from the list before it started
        let Some(e) = j.iter_mut().find(|e| e.id == id) else { return };
        if e.cancel.is_cancelled() {
            e.status = Status::Cancelled;
            return;
        }
        e.status = Status::Preparing;
        e.pending.take().map(|p| (p, e.cancel.clone()))
    };
    let Some((pending, cancel)) = taken else { return };
    ctx.request_repaint();
    let job = match pending {
        Pending::Ready(job) => job,
        Pending::Link(target, opts) => {
            let r = tokio::select! {
                r = pipeline::prepare(&gql, &target, &opts) => r,
                _ = cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
            };
            match r {
                Ok((job, warnings)) => {
                    with_entry(&jobs, id, |e| {
                        e.title = job.title.clone();
                        e.warnings.extend(warnings);
                    });
                    job
                }
                Err(err) => {
                    with_entry(&jobs, id, |e| {
                        e.status = if cancel.is_cancelled() { Status::Cancelled } else { Status::Failed(format!("{err:#}")) };
                    });
                    ctx.request_repaint();
                    return;
                }
            }
        }
    };
    with_entry(&jobs, id, |e| e.status = Status::Running);
    let (jobs2, ctx2) = (jobs.clone(), ctx.clone());
    let chat_fps = job.render_opts.fps as f64;
    let progress: pipeline::ProgressFn = Arc::new(move |stage: Stage| {
        let mut j = jobs2.lock().unwrap();
        let Some(e) = j.iter_mut().find(|e| e.id == id) else { return };
        let mb = |b: u64| b as f64 / 1e6;
        let realtime = Unit::Realtime { per_media_second: 1.0 };
        let saving = matches!(stage, Stage::Video(VodProgress::Remux { .. }) | Stage::Clip(ClipProgress::Remux));
        // (row, label, fraction, detail, speed unit and current value)
        let (key, label, frac, detail, speed) = match stage {
            Stage::Video(VodProgress::Playlist) => (0, "Video", 0.0, "reading playlist".to_string(), None),
            Stage::Video(VodProgress::Segments { done, total, bytes }) => (
                0,
                "Video",
                done as f32 / total.max(1) as f32,
                format!("{done}/{total} segments, {:.0} MB", mb(bytes)),
                Some((Unit::Bytes, bytes as f64)),
            ),
            Stage::Video(VodProgress::Remux { seconds, total }) => {
                (0, "Video", (seconds / total.max(1.0)) as f32, "saving file".to_string(), None)
            }
            Stage::Video(VodProgress::Done) | Stage::Clip(ClipProgress::Done) => (0, "Video", 1.0, "done".to_string(), None),
            Stage::Clip(ClipProgress::Download { bytes, total }) => {
                let frac = total.map_or(0.0, |t| bytes as f32 / t.max(1) as f32);
                (0, "Video", frac, format!("{:.1} MB", mb(bytes)), Some((Unit::Bytes, bytes as f64)))
            }
            Stage::Clip(ClipProgress::Remux) => (0, "Video", 1.0, "saving file".to_string(), None),
            Stage::Chat(c) => (
                1,
                "Chat",
                c.fraction as f32,
                format!("{} messages", c.comments),
                Some((Unit::Count("msg/s"), c.comments as f64)),
            ),
            Stage::Assets { done, total } => (
                2,
                "Emotes",
                done as f32 / total.max(1) as f32,
                format!("{done}/{total} images"),
                Some((Unit::Count("img/s"), done as f64)),
            ),
            Stage::Render(r) => (
                3,
                "Render",
                r.frame as f32 / r.total.max(1) as f32,
                format!("frame {}/{}", r.frame, r.total),
                Some((Unit::Realtime { per_media_second: chat_fps.max(1.0) }, r.frame as f64)),
            ),
            Stage::Stitch { seconds, total } => (
                4,
                "Combine",
                (seconds / total.max(1.0)) as f32,
                format!("{} / {}", util::format_hms(seconds), util::format_hms(total)),
                Some((realtime, seconds)),
            ),
            Stage::Warning(w) => {
                e.warnings.push(w);
                return;
            }
        };
        let row = e.stages.entry(key).or_insert_with(|| StageView {
            label: label.to_string(),
            frac: 0.0,
            detail: String::new(),
            rate: None,
            done: false,
        });
        row.frac = frac.clamp(0.0, 1.0);
        row.detail = detail;
        // Once the file is being saved the download is over, the row shows its average speed
        row.done = saving || (frac >= 1.0 && speed.is_none());
        if let Some((unit, value)) = speed {
            match &mut row.rate {
                // A new kind of progress in the same row (download, then saving) starts a new measurement
                Some(r) if r.unit == unit => r.push(value),
                _ => row.rate = Some(Rate::new(unit, value)),
            }
        }
        ctx2.request_repaint();
    });
    let result = pipeline::run(&gql, &job, &cancel, progress).await;
    with_entry(&jobs, id, |e| match result {
        Ok(out) => {
            e.status = Status::Done;
            e.outputs = Some(out);
            for s in e.stages.values_mut() {
                s.frac = 1.0;
                s.done = true;
            }
        }
        Err(_) if cancel.is_cancelled() => e.status = Status::Cancelled,
        Err(err) => e.status = Status::Failed(format!("{err:#}")),
    });
    ctx.request_repaint();
}
