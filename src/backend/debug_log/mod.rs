mod export;
mod export_format;
mod fs_util;
pub(crate) mod redact;
#[cfg(test)]
mod tests;
mod types;
pub(crate) mod versioning;
mod writer;

pub use types::*;

use crate::{
    error::{AppError, Result},
    platform::paths::is_reparse_or_symlink,
};
use fs_util::open_shared_read;
use serde_json::{Map, Value};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
use versioning::{BACKUPS_DIR_NAME, LOGS_DIR_NAME, MASTER_FILE_NAME};
use writer::{WriterMsg, WriterState};

const WRITER_QUEUE_CAPACITY: usize = 1024;

pub struct DebugLog {
    enabled: AtomicBool,
    mounted: AtomicBool,
    verbosity: AtomicU8,
    dropped_count: Arc<AtomicU64>,
    last_write_error: Arc<Mutex<Option<String>>>,
    active_dir: Mutex<Option<PathBuf>>,
    app_version: Mutex<String>,
    sender: Option<SyncSender<WriterMsg>>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl DebugLog {
    pub fn inert() -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(false),
            mounted: AtomicBool::new(false),
            verbosity: AtomicU8::new(DebugLogVerbosity::Minimal.as_u8()),
            dropped_count: Arc::new(AtomicU64::new(0)),
            last_write_error: Arc::new(Mutex::new(None)),
            active_dir: Mutex::new(None),
            app_version: Mutex::new(env!("CARGO_PKG_VERSION").to_owned()),
            sender: None,
            join_handle: Mutex::new(None),
        })
    }

    pub fn new() -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel(WRITER_QUEUE_CAPACITY);
        let dropped_count = Arc::new(AtomicU64::new(0));
        let last_write_error = Arc::new(Mutex::new(None));
        let mut state = WriterState::new(dropped_count.clone(), last_write_error.clone());
        let handle = thread::Builder::new()
            .name("suonelo-log-writer".to_owned())
            .spawn(move || state.run(rx))
            .ok();
        Arc::new(Self {
            enabled: AtomicBool::new(false),
            mounted: AtomicBool::new(false),
            verbosity: AtomicU8::new(DebugLogVerbosity::Minimal.as_u8()),
            dropped_count,
            last_write_error,
            active_dir: Mutex::new(None),
            app_version: Mutex::new(env!("CARGO_PKG_VERSION").to_owned()),
            sender: handle.as_ref().map(|_| tx),
            join_handle: Mutex::new(handle),
        })
    }

    pub fn allows(&self, required: DebugLogVerbosity) -> bool {
        self.mounted.load(Ordering::Relaxed)
            && self.enabled.load(Ordering::Relaxed)
            && DebugLogVerbosity::from_u8(self.verbosity.load(Ordering::Relaxed)) >= required
    }

    pub fn is_mounted(&self) -> bool {
        self.mounted.load(Ordering::Relaxed)
    }

    pub fn record(
        &self,
        status: LogStatus,
        category: LogCategory,
        verbosity: DebugLogVerbosity,
        action: impl Into<String>,
        summary: Option<String>,
        fields: Option<Map<String, Value>>,
    ) {
        if !self.allows(verbosity) {
            return;
        }
        self.enqueue(status, category, verbosity, action.into(), summary, fields);
    }

    pub(crate) fn record_forced(
        &self,
        status: LogStatus,
        category: LogCategory,
        verbosity: DebugLogVerbosity,
        action: impl Into<String>,
        summary: Option<String>,
        fields: Option<Map<String, Value>>,
    ) {
        if !self.is_mounted() {
            return;
        }
        self.enqueue(status, category, verbosity, action.into(), summary, fields);
    }

    fn enqueue(
        &self,
        status: LogStatus,
        category: LogCategory,
        verbosity: DebugLogVerbosity,
        action: String,
        summary: Option<String>,
        fields: Option<Map<String, Value>>,
    ) {
        let Some(tx) = &self.sender else {
            return;
        };
        let app_version = self
            .app_version
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_owned());
        let record = LogRecord {
            schema: 1,
            ts_ms: now_ms(),
            app_version,
            status,
            category,
            verbosity,
            action,
            summary,
            fields: fields.map(redact::sanitize_map),
        };
        if let Err(TrySendError::Full(_)) = tx.try_send(WriterMsg::Append(record)) {
            self.dropped_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn mount(&self, data_dir: PathBuf, config: DebugLogConfig) {
        self.mount_version(data_dir, config, env!("CARGO_PKG_VERSION"));
    }

    #[cfg(test)]
    pub(crate) fn mount_with_version(
        &self,
        data_dir: PathBuf,
        config: DebugLogConfig,
        app_version: &str,
    ) {
        self.mount_version(data_dir, config, app_version);
    }

    fn mount_version(&self, data_dir: PathBuf, config: DebugLogConfig, app_version: &str) {
        if let Ok(mut guard) = self.app_version.lock() {
            *guard = app_version.to_owned();
        }
        if let Ok(mut guard) = self.active_dir.lock() {
            *guard = Some(data_dir.clone());
        }
        if let Some(tx) = &self.sender {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            let _ = tx.send(WriterMsg::Mount {
                data_dir,
                config,
                app_version: app_version.to_owned(),
                ack: ack_tx,
            });
            let _ = ack_rx.recv();
        }
        self.verbosity
            .store(config.verbosity.as_u8(), Ordering::Release);
        self.enabled.store(config.enabled, Ordering::Release);
        self.mounted.store(true, Ordering::Release);
    }

    pub fn set_config(&self, config: DebugLogConfig) {
        let was_enabled = self.enabled.swap(config.enabled, Ordering::AcqRel);
        self.verbosity
            .store(config.verbosity.as_u8(), Ordering::Release);
        if was_enabled != config.enabled
            && self.is_mounted()
            && let Some(tx) = &self.sender
        {
            let _ = tx.send(WriterMsg::ConfigChanged { config });
        }
    }

    pub fn status(&self) -> DebugLogStatusDto {
        let Some(data_dir) = self.active_dir() else {
            return empty_status(None);
        };
        self.flush_blocking();
        let logs_dir = data_dir.join(LOGS_DIR_NAME);
        let master = logs_dir.join(MASTER_FILE_NAME);
        let (entry_count, master_bytes) = inspect_master(&master);
        let backup_count = count_backups(&logs_dir.join(BACKUPS_DIR_NAME));
        let last_write_error = self
            .last_write_error
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        DebugLogStatusDto {
            has_entries: entry_count > 0,
            entry_count,
            master_bytes,
            backup_count,
            last_write_error,
        }
    }

    pub fn count_export(&self, filter: &DebugLogExportFilter) -> Result<DebugLogExportCountDto> {
        let data_dir = self.require_active_dir()?;
        self.flush_blocking();
        let master = data_dir.join(LOGS_DIR_NAME).join(MASTER_FILE_NAME);
        export::count_matching(&master, filter, now_ms())
    }

    pub fn export_txt(
        &self,
        filter: &DebugLogExportFilter,
        destination: &Path,
    ) -> Result<DebugLogExportResultDto> {
        let data_dir = self.require_active_dir()?;
        self.flush_blocking();
        let master = data_dir.join(LOGS_DIR_NAME).join(MASTER_FILE_NAME);
        let app_version = self
            .app_version
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_owned());
        export::export_to_txt(&master, filter, destination, now_ms(), &app_version)
    }

    pub fn clear_master(&self) -> Result<DebugLogStatusDto> {
        let _ = self.require_active_dir()?;
        if let Some(tx) = &self.sender {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            let _ = tx.send(WriterMsg::ClearMaster(ack_tx));
            match ack_rx.recv() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    return Err(AppError::new(
                        "debug_log",
                        "debug_log",
                        format!("Could not clear debug logs: {err}"),
                        true,
                    ));
                }
                Err(_) => {}
            }
        }
        Ok(self.status())
    }

    pub fn flush_blocking(&self) {
        if let Some(tx) = &self.sender {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(WriterMsg::Flush(ack_tx)).is_ok() {
                let _ = ack_rx.recv();
            }
        }
    }

    pub async fn flush_and_shutdown(&self) {
        self.enabled.store(false, Ordering::Release);
        let sender = self.sender.clone();
        let handle = self.join_handle.lock().ok().and_then(|mut g| g.take());
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(tx) = sender {
                let (ack_tx, ack_rx) = mpsc::sync_channel(1);
                if tx.send(WriterMsg::Shutdown(ack_tx)).is_ok() {
                    let _ = ack_rx.recv();
                }
            }
            if let Some(join) = handle {
                let _ = join.join();
            }
        })
        .await;
    }

    fn active_dir(&self) -> Option<PathBuf> {
        self.active_dir.lock().ok().and_then(|guard| guard.clone())
    }

    fn require_active_dir(&self) -> Result<PathBuf> {
        self.active_dir().ok_or_else(|| {
            AppError::new(
                "storage_not_ready",
                "storage",
                "Choose or reconnect a data folder first.",
                true,
            )
        })
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn empty_status(last_write_error: Option<String>) -> DebugLogStatusDto {
    DebugLogStatusDto {
        has_entries: false,
        entry_count: 0,
        master_bytes: 0,
        backup_count: 0,
        last_write_error,
    }
}

fn inspect_master(path: &Path) -> (u64, u64) {
    let Ok(file) = open_shared_read(path) else {
        return (0, 0);
    };
    let bytes = file.metadata().map_or(0, |m| m.len());
    if bytes == 0 {
        return (0, 0);
    }
    let count = BufReader::new(file)
        .lines()
        .map_while(std::result::Result::ok)
        .filter(|line| !line.trim().is_empty())
        .count() as u64;
    (count, bytes)
}

fn count_backups(backups_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let path = entry.path();
            path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m))
        })
        .count() as u64
}
