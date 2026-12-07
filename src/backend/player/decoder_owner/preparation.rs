use super::{DecoderInfo, Reply};
use crate::player::DecoderOpener;
use crate::player::decoder::PlayerDecoder;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle, Thread};

enum Work {
    Open {
        path: PathBuf,
        epoch: u64,
        reply: Reply<DecoderInfo>,
    },
    Shutdown,
}
pub(super) struct Completion {
    pub epoch: u64,
    pub decoded: Result<PlayerDecoder, String>,
    pub reply: Reply<DecoderInfo>,
}

/// Managed preparation can open the next file while the decoder keeps rendering
/// the current file. Every handle remains owned and joined through shutdown.
pub(super) struct Preparation {
    tx: mpsc::Sender<Work>,
    results: mpsc::Receiver<Completion>,
    thread: Option<JoinHandle<()>>,
}
impl Preparation {
    pub fn new(opener: DecoderOpener, decoder_thread: Thread, sequence: Arc<AtomicU64>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (completed, results) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("suonelo-prepare".into())
            .spawn(move || {
                while let Ok(work) = rx.recv() {
                    match work {
                        Work::Shutdown => return,
                        Work::Open { path, epoch, reply } => {
                            let decoded = if sequence.load(Ordering::Acquire) == epoch {
                                opener(&path)
                            } else {
                                Err("Transport operation superseded.".into())
                            };
                            if completed
                                .send(Completion {
                                    epoch,
                                    decoded,
                                    reply,
                                })
                                .is_err()
                            {
                                return;
                            }
                            decoder_thread.unpark();
                        }
                    }
                }
            })
            .expect("source preparation owner");
        Self {
            tx,
            results,
            thread: Some(thread),
        }
    }
    pub fn start(&self, path: PathBuf, epoch: u64, reply: Reply<DecoderInfo>) {
        if let Err(mpsc::SendError(Work::Open { reply, .. })) =
            self.tx.send(Work::Open { path, epoch, reply })
        {
            let _ = reply.send(Err("Source preparation owner stopped.".into()));
        }
    }
    pub fn completed(&self) -> Option<Completion> {
        self.results.try_recv().ok()
    }
}
impl Drop for Preparation {
    fn drop(&mut self) {
        let _ = self.tx.send(Work::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
