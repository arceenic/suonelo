use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::Instant,
};

use serde::Serialize;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    app::App,
    media::{
        MediaError,
        explore_artwork::{Ladder, SourceClass, TransformWorker, VariantSet},
    },
};

const MAX_QUEUED: usize = 4;

struct Job {
    bytes: Vec<u8>,
    class: SourceClass,
    ladder: Ladder,
    cancel: CancellationToken,
    cycle: u64,
    identity: i64,
    reply: oneshot::Sender<Result<VariantSet, MediaError>>,
    queued: Instant,
}

pub(super) struct TransformRequest {
    pub bytes: Vec<u8>,
    pub class: SourceClass,
    pub ladder: Ladder,
    pub cancel: CancellationToken,
    pub cycle: u64,
    pub identity: i64,
    pub foreground: bool,
}

#[derive(Default)]
struct Queue {
    foreground: VecDeque<Job>,
    speculative: VecDeque<Job>,
    started: bool,
}

#[derive(Default)]
pub(crate) struct CpuWorker {
    queue: Mutex<Queue>,
    ready: Notify,
    cycle: AtomicU64,
    running: AtomicU64,
    completed: AtomicU64,
    cancelled: AtomicU64,
    queue_micros: AtomicU64,
    transform_micros: AtomicU64,
    peak_bytes: AtomicU64,
    dispatch: Mutex<String>,
    operation: AtomicI64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerSnapshot {
    pub lifecycle_generation: u64,
    pub running: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub queued: usize,
    pub queue_micros: u64,
    pub transform_micros: u64,
    pub peak_bytes: u64,
    pub cpu_extensions: String,
    pub operation: i64,
}

impl CpuWorker {
    pub fn snapshot(&self) -> WorkerSnapshot {
        let queue = self
            .queue
            .lock()
            .expect("artwork worker queue mutex poisoned");
        WorkerSnapshot {
            lifecycle_generation: self.cycle.load(Ordering::Relaxed),
            running: self.running.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            queued: queue.foreground.len() + queue.speculative.len(),
            queue_micros: self.queue_micros.load(Ordering::Relaxed),
            transform_micros: self.transform_micros.load(Ordering::Relaxed),
            peak_bytes: self.peak_bytes.load(Ordering::Relaxed),
            cpu_extensions: self
                .dispatch
                .lock()
                .expect("artwork worker dispatch mutex poisoned")
                .clone(),
            operation: self.operation.load(Ordering::Relaxed),
        }
    }

    pub(super) fn promote(&self, identity: i64) {
        let mut queue = self
            .queue
            .lock()
            .expect("artwork worker queue mutex poisoned");
        if let Some(index) = queue
            .speculative
            .iter()
            .position(|job| job.identity == identity)
            && let Some(job) = queue.speculative.remove(index)
        {
            queue.foreground.push_back(job);
        }
    }

    pub(super) async fn transform(
        self: &Arc<Self>,
        app: &Arc<App>,
        request: TransformRequest,
    ) -> Result<VariantSet, MediaError> {
        let TransformRequest {
            bytes,
            class,
            ladder,
            cancel,
            cycle,
            identity,
            foreground,
        } = request;
        let (reply, receiver) = oneshot::channel();
        let start = {
            let mut queue = self
                .queue
                .lock()
                .expect("artwork worker queue mutex poisoned");
            if queue.foreground.len() + queue.speculative.len() >= MAX_QUEUED
                || app.stop.is_cancelled()
            {
                return Err(MediaError::cancelled());
            }
            let job = Job {
                bytes,
                class,
                ladder,
                cancel,
                cycle,
                identity,
                reply,
                queued: Instant::now(),
            };
            if foreground {
                queue.foreground.push_back(job);
            } else {
                queue.speculative.push_back(job);
            }
            let start = !queue.started;
            queue.started = true;
            start
        };
        if start {
            let worker = self.clone();
            let stop = app.stop.clone();
            app.tasks.spawn(async move {
                worker.run(stop).await;
            });
        }
        self.ready.notify_one();
        receiver
            .await
            .unwrap_or_else(|_| Err(MediaError::cancelled()))
    }

    async fn pop_or_wait(
        &self,
        stop: &CancellationToken,
        worker: &mut Option<TransformWorker>,
    ) -> Option<Job> {
        loop {
            let notified = self.ready.notified();
            let next = {
                let mut queue = self
                    .queue
                    .lock()
                    .expect("artwork worker queue mutex poisoned");
                queue
                    .foreground
                    .pop_front()
                    .or_else(|| queue.speculative.pop_front())
            };
            if let Some(job) = next {
                return Some(job);
            }
            if worker.is_some() {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => return None,
                    _ = notified => continue,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(20)) => {
                        // Release resize scratch buffers when artwork encoding goes idle.
                        *worker = None;
                        continue;
                    }
                }
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => return None,
                _ = notified => continue,
            }
        }
    }

    async fn execute_job(&self, job: Job, worker: &mut Option<TransformWorker>) {
        self.cycle.store(job.cycle, Ordering::Relaxed);
        self.operation.store(job.identity, Ordering::Relaxed);
        self.queue_micros
            .fetch_add(job.queued.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.running.store(1, Ordering::Release);
        let mut active_worker = worker.take().unwrap_or_default();
        // Never select/drop this join on cancellation. Ownership and the one-worker slot
        // remain here until the actual CPU closure exits, even if all requesters disappear.
        let joined = tokio::task::spawn_blocking(move || {
            let result = active_worker.transform(&job.bytes, job.class, job.ladder, &job.cancel);
            (active_worker, job.reply, result)
        })
        .await;
        self.running.store(0, Ordering::Release);
        match joined {
            Ok((reusable, reply, result)) => {
                *worker = Some(reusable);
                if let Ok(set) = &result {
                    self.transform_micros
                        .fetch_add((set.timings.total_ms * 1000.0) as u64, Ordering::Relaxed);
                    self.peak_bytes
                        .fetch_max(set.timings.estimated_peak_bytes, Ordering::Relaxed);
                    self.completed.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.cancelled.fetch_add(1, Ordering::Relaxed);
                }
                let _ = reply.send(result);
            }
            Err(_) => {
                *worker = None;
                self.cancelled.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    async fn run(&self, stop: CancellationToken) {
        let mut worker: Option<TransformWorker> = None;
        let initial = TransformWorker::default();
        *self
            .dispatch
            .lock()
            .expect("artwork worker dispatch mutex poisoned") = initial.cpu_extensions();
        drop(initial);
        while let Some(job) = self.pop_or_wait(&stop, &mut worker).await {
            if job.cancel.is_cancelled() || stop.is_cancelled() {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                let _ = job.reply.send(Err(MediaError::cancelled()));
                continue;
            }
            self.execute_job(job, &mut worker).await;
        }
        let mut queue = self
            .queue
            .lock()
            .expect("artwork worker queue mutex poisoned");
        queue.foreground.clear();
        queue.speculative.clear();
    }
}
