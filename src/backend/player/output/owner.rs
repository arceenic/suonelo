mod measurements;
mod render;
mod worker;
use super::{ExternalVolumePoller, OpenedOutput, OutputRequest, SinkMeasurement, VolumeControl};
use crate::player::SinkOpener;
use crate::player::blocks::{OutputPipe, PcmBlock, TransportToken};
use crate::player::control::ControlSignal;
use crate::player::dto::SignalPathDto;
use measurements::Measurements;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;
use worker::owner_loop;

type Reply<T> = mpsc::SyncSender<Result<T, String>>;

enum Operation {
    Open {
        request: OutputRequest,
        epoch: u64,
        reply: Reply<AcceptedOutput>,
    },
    Bind {
        session: u64,
        pipe: OutputPipe,
        reply: Reply<()>,
    },
    Pause {
        session: u64,
        reply: Reply<()>,
    },
    Resume {
        session: u64,
        reply: Reply<()>,
    },
    Flush {
        session: u64,
        token: TransportToken,
        reply: Reply<()>,
    },
    Drain {
        session: u64,
        reply: Reply<()>,
    },
    Close {
        session: u64,
        reply: Reply<()>,
    },
    ReleaseAll {
        reply: Reply<()>,
    },
    Shutdown,
}

pub(in crate::player) struct AcceptedOutput {
    pub signal_path: SignalPathDto,
    pub volume_control: Option<VolumeControl>,
    pub initial_volume: Option<f32>,
    pub external_volume: Option<ExternalVolumePoller>,
    pub sink: OutputHandle,
}

/// Native handles are created, rendered and destroyed by this persistent owner.
pub(in crate::player) struct OutputOwner {
    tx: mpsc::Sender<Operation>,
    thread: Option<JoinHandle<()>>,
    control: Arc<ControlSignal>,
    sequence: Arc<AtomicU64>,
}

struct Session {
    opened: OpenedOutput,
    id: u64,
    pipe: Option<OutputPipe>,
    pending: Option<(PcmBlock, usize)>,
    token: Option<TransportToken>,
    running: bool,
    activated: bool,
    measurements: Arc<Measurements>,
}

impl OutputOwner {
    pub fn new(
        opener: SinkOpener,
        control: Arc<ControlSignal>,
        sequence: Arc<AtomicU64>,
        volume: Arc<AtomicU32>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let (wake, admission, sender) = (control.clone(), sequence.clone(), tx.clone());
        let thread = thread::Builder::new()
            .name("suonelo-output".into())
            .spawn(move || owner_loop(rx, sender, opener, wake, admission, volume))
            .expect("audio output owner");
        Self {
            tx,
            thread: Some(thread),
            control,
            sequence,
        }
    }

    pub fn thread(&self) -> Thread {
        self.thread.as_ref().expect("output owner").thread().clone()
    }

    /// Barrier behind any superseded native open: ACK means all native resources
    /// are closed, including a result that was never installed in the transport.
    pub fn release_all(&self) -> Result<(), String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Operation::ReleaseAll { reply: tx })
            .map_err(|_| "Output owner stopped.")?;
        self.thread().unpark();
        rx.recv().map_err(|_| "Output owner stopped.")?
    }

    pub fn open(&self, request: &OutputRequest, epoch: u64) -> Result<AcceptedOutput, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Operation::Open {
                request: request.clone(),
                epoch,
                reply: tx,
            })
            .map_err(|_| "Output owner stopped.")?;
        self.thread().unpark();
        loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(result) if self.sequence.load(Ordering::Acquire) == epoch => return result,
                Ok(_) => return Err("Transport operation superseded.".into()),
                Err(mpsc::RecvTimeoutError::Timeout)
                    if self.sequence.load(Ordering::Acquire) == epoch =>
                {
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err("Transport operation superseded.".into());
                }
                Err(_) => return Err("Output owner stopped.".into()),
            }
        }
    }
}

impl Drop for OutputOwner {
    fn drop(&mut self) {
        self.control.interrupt();
        let _ = self.tx.send(Operation::Shutdown);
        self.thread().unpark();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(in crate::player) struct OutputHandle {
    tx: mpsc::Sender<Operation>,
    thread: Thread,
    session: u64,
    measurements: Arc<Measurements>,
}

impl OutputHandle {
    fn command(&self, build: impl FnOnce(u64, Reply<()>) -> Operation) -> Result<(), String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(build(self.session, tx))
            .map_err(|_| "Output owner stopped.")?;
        self.thread.unpark();
        rx.recv().map_err(|_| "Output owner stopped.")?
    }

    pub fn bind(&self, pipe: OutputPipe) -> Result<(), String> {
        self.command(|session, reply| Operation::Bind {
            session,
            pipe,
            reply,
        })
    }

    pub fn measurement(&self) -> SinkMeasurement {
        self.measurements.read()
    }

    pub fn error(&self) -> Option<String> {
        self.measurements
            .error
            .lock()
            .expect("output measurement error mutex poisoned")
            .take()
    }

    pub fn wake(&self) {
        self.thread.unpark();
    }

    pub fn pause(&self) -> Result<(), String> {
        self.command(|session, reply| Operation::Pause { session, reply })
    }

    pub fn resume(&self) -> Result<(), String> {
        self.command(|session, reply| Operation::Resume { session, reply })
    }

    pub fn flush(&self, token: TransportToken) -> Result<(), String> {
        self.command(|session, reply| Operation::Flush {
            session,
            token,
            reply,
        })
    }

    pub fn drain(&self) -> Result<(), String> {
        self.command(|session, reply| Operation::Drain { session, reply })
    }

    pub fn close(&self) -> Result<(), String> {
        self.command(|session, reply| Operation::Close { session, reply })
    }
}

impl Drop for OutputHandle {
    fn drop(&mut self) {
        if thread::current().id() != self.thread.id() {
            let _ = self.command(|session, reply| Operation::Close { session, reply });
        }
    }
}
