use super::{
    DebugLogConfig, DebugLogVerbosity, LogCategory, LogRecord, LogStatus,
    fs_util::{ensure_private_dir, file_is_non_empty, open_private_append, reject_symlink},
    now_ms,
    versioning::{
        LOGS_DIR_NAME, MASTER_FILE_NAME, VERSION_FILE_NAME, handle_mount_versioning,
        write_version_file,
    },
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender},
    },
};

pub(super) enum WriterMsg {
    Mount {
        data_dir: PathBuf,
        config: DebugLogConfig,
        app_version: String,
        ack: SyncSender<()>,
    },
    ConfigChanged {
        config: DebugLogConfig,
    },
    Append(LogRecord),
    ClearMaster(SyncSender<io::Result<()>>),
    Flush(SyncSender<()>),
    Shutdown(SyncSender<()>),
}

pub(super) struct WriterState {
    logs_dir: Option<PathBuf>,
    app_version: String,
    dropped_count: Arc<AtomicU64>,
    last_write_error: Arc<Mutex<Option<String>>>,
}

impl WriterState {
    pub(super) fn new(
        dropped_count: Arc<AtomicU64>,
        last_write_error: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            logs_dir: None,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            dropped_count,
            last_write_error,
        }
    }

    pub(super) fn run(&mut self, rx: Receiver<WriterMsg>) {
        while let Ok(msg) = rx.recv() {
            match msg {
                WriterMsg::Mount {
                    data_dir,
                    config,
                    app_version,
                    ack,
                } => {
                    self.handle_mount(data_dir, config, app_version);
                    let _ = ack.send(());
                }
                WriterMsg::ConfigChanged { config } => self.handle_config_changed(config),
                WriterMsg::Append(record) => self.append_with_dropped_notice(record),
                WriterMsg::ClearMaster(ack) => {
                    let result = self.handle_clear_master();
                    let _ = ack.send(result);
                }
                WriterMsg::Flush(ack) => {
                    let _ = ack.send(());
                }
                WriterMsg::Shutdown(ack) => {
                    let _ = ack.send(());
                    break;
                }
            }
        }
    }

    fn handle_mount(&mut self, data_dir: PathBuf, config: DebugLogConfig, app_version: String) {
        self.app_version = app_version;
        let logs_dir = data_dir.join(LOGS_DIR_NAME);
        let upgrade_record = handle_mount_versioning(&logs_dir, &self.app_version, config.enabled);
        match upgrade_record {
            Ok(Some(record)) => {
                self.logs_dir = Some(logs_dir);
                self.write_record(&record);
            }
            Ok(None) => {
                self.logs_dir = Some(logs_dir);
                self.clear_error();
            }
            Err(err) => {
                self.logs_dir = Some(logs_dir);
                self.set_error(format!("Could not prepare debug log backup: {err}"));
            }
        }
    }

    fn handle_config_changed(&mut self, config: DebugLogConfig) {
        if config.enabled {
            let record = LogRecord {
                schema: 1,
                ts_ms: now_ms(),
                app_version: self.app_version.clone(),
                status: LogStatus::Info,
                category: LogCategory::Settings,
                verbosity: DebugLogVerbosity::Minimal,
                action: format!(
                    "Debug logging enabled (verbosity: {})",
                    config.verbosity.label()
                ),
                summary: None,
                fields: None,
            };
            self.write_record(&record);
        } else if self.master_is_non_empty() {
            let record = LogRecord {
                schema: 1,
                ts_ms: now_ms(),
                app_version: self.app_version.clone(),
                status: LogStatus::Info,
                category: LogCategory::Settings,
                verbosity: DebugLogVerbosity::Minimal,
                action: "Debug logging disabled".to_owned(),
                summary: None,
                fields: None,
            };
            self.write_record(&record);
        }
    }

    fn append_with_dropped_notice(&mut self, record: LogRecord) {
        let dropped = self.dropped_count.swap(0, Ordering::AcqRel);
        if dropped > 0 {
            let notice = LogRecord {
                schema: 1,
                ts_ms: now_ms(),
                app_version: self.app_version.clone(),
                status: LogStatus::Warning,
                category: LogCategory::System,
                verbosity: DebugLogVerbosity::Minimal,
                action: "Debug log buffer overflow".to_owned(),
                summary: Some(format!(
                    "Dropped {dropped} debug log entries while the writer queue was full."
                )),
                fields: None,
            };
            self.write_record(&notice);
        }
        self.write_record(&record);
    }

    fn write_record(&mut self, record: &LogRecord) {
        let Some(logs_dir) = self.logs_dir.clone() else {
            return;
        };
        if let Err(err) = append_record_to_dir(&logs_dir, &self.app_version, record) {
            self.set_error(format!("Could not write debug log: {err}"));
        } else {
            self.clear_error();
        }
    }

    fn handle_clear_master(&mut self) -> io::Result<()> {
        let Some(logs_dir) = &self.logs_dir else {
            return Ok(());
        };
        let master = logs_dir.join(MASTER_FILE_NAME);
        if !master.exists() {
            self.clear_error();
            return Ok(());
        }
        reject_symlink(&master)?;
        match fs::remove_file(&master) {
            Ok(()) => {
                self.clear_error();
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.clear_error();
                Ok(())
            }
            Err(err) => {
                self.set_error(format!("Could not clear debug log: {err}"));
                Err(err)
            }
        }
    }

    fn master_is_non_empty(&self) -> bool {
        self.logs_dir
            .as_ref()
            .is_some_and(|dir| file_is_non_empty(&dir.join(MASTER_FILE_NAME)))
    }

    fn set_error(&self, message: String) {
        if let Ok(mut guard) = self.last_write_error.lock() {
            *guard = Some(message);
        }
    }

    fn clear_error(&self) {
        if let Ok(mut guard) = self.last_write_error.lock() {
            *guard = None;
        }
    }
}

fn append_record_to_dir(logs_dir: &Path, app_version: &str, record: &LogRecord) -> io::Result<()> {
    ensure_private_dir(logs_dir)?;
    let version_path = logs_dir.join(VERSION_FILE_NAME);
    if !version_path.exists() {
        write_version_file(logs_dir, app_version)?;
    }
    let mut line = serde_json::to_vec(record)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    line.push(b'\n');
    let mut file = open_private_append(&logs_dir.join(MASTER_FILE_NAME))?;
    file.write_all(&line)?;
    file.flush()
}
