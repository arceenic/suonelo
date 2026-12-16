mod preparation;
mod worker;
use super::blocks::{BlockHeader, DecoderPipe};
use super::control::ControlSignal;
use super::decoder::PlayerDecoder;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;
use worker::decoder_loop;

type Reply<T> = mpsc::SyncSender<Result<T, String>>;
#[derive(Clone, Copy)]
pub(super) struct DecoderInfo {
    pub rate: u32,
    pub channels: u16,
    pub bits: u8,
    pub lossless: bool,
    pub total: Option<u64>,
    pub duration_samples: u64,
}
impl DecoderInfo {
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    pub fn channels(&self) -> u16 {
        self.channels
    }
    pub fn bits_per_sample(&self) -> u8 {
        self.bits
    }
    pub fn is_lossless(&self) -> bool {
        self.lossless
    }
    pub fn total_samples(&self) -> Option<u64> {
        self.total
    }
    fn read(decoder: &PlayerDecoder) -> Self {
        Self {
            rate: decoder.sample_rate(),
            channels: decoder.channels(),
            bits: decoder.bits_per_sample(),
            lossless: decoder.is_lossless(),
            total: decoder.exact_total_samples(),
            duration_samples: decoder.total_samples(),
        }
    }
}

enum Command {
    Load {
        path: PathBuf,
        epoch: u64,
        reply: Reply<DecoderInfo>,
    },
    Bind {
        pipe: DecoderPipe,
        header: BlockHeader,
        frames: usize,
        reply: Reply<()>,
    },
    Seek {
        frame: u64,
        header: BlockHeader,
        epoch: u64,
        reply: Reply<u64>,
    },
    Run(bool),
    Pause {
        reply: Reply<()>,
    },
    Prepare {
        path: PathBuf,
        epoch: u64,
        reply: Reply<DecoderInfo>,
    },
    InstallPrepared {
        header: BlockHeader,
        reply: Reply<()>,
    },
    Shutdown,
}

pub(super) struct DecoderProgress {
    pub eof: AtomicBool,
    pub produced: AtomicU64,
    slot_waits: Arc<AtomicU64>,
    error: std::sync::Mutex<Option<String>>,
}

/// A persistent owner joins on shutdown even when an open/seek has been superseded.
/// Period transfer uses only the preallocated SPSC slots, with no per-period RPC.
pub(super) struct DecoderOwner {
    tx: mpsc::Sender<Command>,
    thread: Option<JoinHandle<()>>,
    control: Arc<ControlSignal>,
    sequence: Arc<AtomicU64>,
    pub progress: Arc<DecoderProgress>,
}

impl DecoderOwner {
    pub fn new(
        control: Arc<ControlSignal>,
        sequence: Arc<AtomicU64>,
        slot_waits: Arc<AtomicU64>,
        opener: super::DecoderOpener,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(DecoderProgress {
            eof: AtomicBool::new(false),
            produced: AtomicU64::new(0),
            error: std::sync::Mutex::new(None),
            slot_waits,
        });
        let (wake, admission, output) = (control.clone(), sequence.clone(), progress.clone());
        let thread = thread::Builder::new()
            .name("suonelo-decoder".into())
            .spawn(move || decoder_loop(rx, wake, admission, output, opener))
            .expect("decoder owner");
        Self {
            tx,
            thread: Some(thread),
            control,
            sequence,
            progress,
        }
    }
    pub fn thread(&self) -> Thread {
        self.thread
            .as_ref()
            .expect("decoder owner")
            .thread()
            .clone()
    }
    pub fn open(&self, path: &Path, epoch: u64) -> Result<DecoderInfo, String> {
        self.request(epoch, |reply| Command::Load {
            path: path.to_path_buf(),
            epoch,
            reply,
        })
    }
    pub fn bind(
        &self,
        pipe: DecoderPipe,
        header: BlockHeader,
        frames: usize,
        epoch: u64,
    ) -> Result<(), String> {
        self.request(epoch, |reply| Command::Bind {
            pipe,
            header,
            frames,
            reply,
        })
    }
    pub fn seek(&self, frame: u64, header: BlockHeader, epoch: u64) -> Result<u64, String> {
        self.request(epoch, |reply| Command::Seek {
            frame,
            header,
            epoch,
            reply,
        })
    }
    pub fn run(&self, running: bool) {
        let _ = self.tx.send(Command::Run(running));
        self.thread().unpark();
    }
    pub fn pause(&self, epoch: u64) -> Result<(), String> {
        self.request(epoch, |reply| Command::Pause { reply })
    }
    pub fn prepare(&self, path: &Path, epoch: u64) -> Result<DecoderInfo, String> {
        self.request(epoch, |reply| Command::Prepare {
            path: path.to_path_buf(),
            epoch,
            reply,
        })
    }
    pub fn install_prepared(&self, header: BlockHeader, epoch: u64) -> Result<(), String> {
        self.request(epoch, |reply| Command::InstallPrepared { header, reply })
    }
    pub fn error(&self) -> Option<String> {
        self.progress
            .error
            .lock()
            .expect("decoder error mutex poisoned")
            .take()
    }
    fn request<T>(&self, epoch: u64, build: impl FnOnce(Reply<T>) -> Command) -> Result<T, String> {
        if self.sequence.load(Ordering::Acquire) != epoch {
            return Err("Transport operation superseded.".into());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(build(tx))
            .map_err(|_| "Decoder owner stopped.")?;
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
                Err(_) => return Err("Decoder owner stopped.".into()),
            }
        }
    }
}
impl Drop for DecoderOwner {
    fn drop(&mut self) {
        self.control.interrupt();
        let _ = self.tx.send(Command::Shutdown);
        self.thread().unpark();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
