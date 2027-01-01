use super::{
    DebugLogVerbosity, LogCategory, LogRecord, LogStatus,
    fs_util::{
        atomic_copy_file, atomic_write_bytes, ensure_private_dir, file_is_non_empty,
        next_collision_free_path, open_private_write_truncate, open_shared_read, reject_symlink,
        replace_file_atomically,
    },
    now_ms,
};
use crate::{
    error::{AppError, Result},
    platform::paths::is_reparse_or_symlink,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fmt, fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const LOGS_DIR_NAME: &str = "logs";
pub(super) const MASTER_FILE_NAME: &str = "suonelo.jsonl";
pub(super) const VERSION_FILE_NAME: &str = ".version";
pub(super) const BACKUPS_DIR_NAME: &str = "backups";
const TAIL_HEAL_BYTES: u64 = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct SemVer(pub u64, pub u64, pub u64);

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

pub(crate) fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let core = trimmed
        .split(['-', '+'])
        .next()
        .filter(|part| !part.is_empty())?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer(major, minor, patch))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionProbe {
    app_version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TsProbe {
    ts_ms: u64,
}

pub(super) fn read_version_file(logs_dir: &Path) -> Option<SemVer> {
    let path = logs_dir.join(VERSION_FILE_NAME);
    reject_symlink(&path).ok()?;
    let text = fs::read_to_string(path).ok()?;
    parse_semver(&text)
}

pub(super) fn write_version_file(logs_dir: &Path, version: &str) -> io::Result<()> {
    let path = logs_dir.join(VERSION_FILE_NAME);
    atomic_write_bytes(&path, version.as_bytes())
}

fn read_last_entry_version(master_path: &Path) -> Option<SemVer> {
    let mut file = open_shared_read(master_path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_HEAL_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_ok() {
        let mut reader = BufReader::new(&mut file);
        let mut discarded = String::new();
        let _ = reader.read_line(&mut discarded);
        if let Some(found) = last_version_in_lines(reader) {
            return Some(found);
        }
    }
    let file = open_shared_read(master_path).ok()?;
    last_version_in_lines(BufReader::new(file))
}

fn last_version_in_lines<R: BufRead>(reader: R) -> Option<SemVer> {
    let mut last = None;
    for line in reader.lines().map_while(std::result::Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(probe) = serde_json::from_str::<VersionProbe>(trimmed)
            && let Some(ver) = parse_semver(&probe.app_version)
        {
            last = Some(ver);
        }
    }
    last
}

pub(crate) fn handle_mount_versioning(
    logs_dir: &Path,
    current_str: &str,
    enabled: bool,
) -> io::Result<Option<LogRecord>> {
    let Some(current) = parse_semver(current_str) else {
        return Ok(None);
    };
    let master_path = logs_dir.join(MASTER_FILE_NAME);
    if !file_is_non_empty(&master_path) {
        if logs_dir.is_dir() {
            write_version_file(logs_dir, &current.to_string())?;
        }
        return Ok(None);
    }
    let previous = read_version_file(logs_dir).or_else(|| read_last_entry_version(&master_path));
    let Some(previous) = previous else {
        write_version_file(logs_dir, &current.to_string())?;
        return Ok(None);
    };
    if current <= previous {
        return Ok(None);
    }
    let backups_dir = logs_dir.join(BACKUPS_DIR_NAME);
    ensure_private_dir(&backups_dir)?;
    let backup_path =
        next_collision_free_path(&backups_dir, &format!("suonelo-v{previous}"), "jsonl");
    let backup_name = backup_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup.jsonl")
        .to_owned();
    atomic_copy_file(&master_path, &backup_path)?;
    write_version_file(logs_dir, &current.to_string())?;
    if !enabled {
        return Ok(None);
    }
    Ok(Some(LogRecord {
        schema: 1,
        ts_ms: now_ms(),
        app_version: current.to_string(),
        status: LogStatus::Info,
        category: LogCategory::System,
        verbosity: DebugLogVerbosity::Minimal,
        action: "App upgraded".to_owned(),
        summary: Some(format!(
            "Suonelo upgraded from v{previous} to v{current}; backup saved as {backup_name}"
        )),
        fields: None,
    }))
}

pub(crate) fn relocate_logs(source_dir: &Path, target_dir: &Path) -> Result<()> {
    relocate_logs_io(source_dir, target_dir).map_err(|err| {
        AppError::new(
            "storage",
            "storage",
            format!("Could not migrate debug logs: {err}"),
            true,
        )
    })
}

fn relocate_logs_io(source_dir: &Path, target_dir: &Path) -> io::Result<()> {
    let source_logs = source_dir.join(LOGS_DIR_NAME);
    if !source_logs.exists() {
        return Ok(());
    }
    reject_symlink(&source_logs)?;
    let source_master = source_logs.join(MASTER_FILE_NAME);
    let source_backups = source_logs.join(BACKUPS_DIR_NAME);
    let has_master = file_is_non_empty(&source_master);
    let has_backups = source_backups.is_dir() && has_jsonl_backup(&source_backups);
    if !has_master && !has_backups {
        return Ok(());
    }
    let target_logs = target_dir.join(LOGS_DIR_NAME);
    ensure_private_dir(&target_logs)?;
    if has_master {
        merge_or_copy_master(&source_master, &target_logs)?;
    }
    if has_backups {
        merge_backups(&source_backups, &target_logs.join(BACKUPS_DIR_NAME))?;
    }
    reconcile_version_file(&source_logs, &target_logs)?;
    Ok(())
}

fn has_jsonl_backup(dir: &Path) -> bool {
    reject_symlink(dir).is_ok()
        && fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "jsonl")
                    && fs::symlink_metadata(entry.path())
                        .is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m))
            })
        })
}

fn merge_or_copy_master(source_master: &Path, target_logs: &Path) -> io::Result<()> {
    let target_master = target_logs.join(MASTER_FILE_NAME);
    reject_symlink(&target_master)?;
    if !file_is_non_empty(&target_master) {
        return atomic_copy_file(source_master, &target_master);
    }
    let target_backups = target_logs.join(BACKUPS_DIR_NAME);
    ensure_private_dir(&target_backups)?;
    let unix_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let snapshot = next_collision_free_path(
        &target_backups,
        &format!("suonelo-pre-relocate-{unix_ts}"),
        "jsonl",
    );
    atomic_copy_file(&target_master, &snapshot)?;
    let merging = target_logs.join(".suonelo.jsonl.merging");
    let merge_res = merge_jsonl_chronological(source_master, &target_master, &merging);
    if let Err(err) = merge_res {
        let _ = fs::remove_file(&merging);
        return Err(err);
    }
    if let Err(err) = replace_file_atomically(&merging, &target_master) {
        let _ = fs::remove_file(&merging);
        return Err(err);
    }
    Ok(())
}

fn next_valid_line(reader: &mut BufReader<fs::File>) -> io::Result<Option<(u64, String)>> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            continue;
        }
        if let Ok(probe) = serde_json::from_str::<TsProbe>(trimmed) {
            return Ok(Some((probe.ts_ms, trimmed.to_owned())));
        }
    }
}

fn merge_jsonl_chronological(left: &Path, right: &Path, output: &Path) -> io::Result<()> {
    let mut r_left = BufReader::new(open_shared_read(left)?);
    let mut r_right = BufReader::new(open_shared_read(right)?);
    let file = open_private_write_truncate(output)?;
    let mut writer = BufWriter::new(file);
    let mut cur_left = next_valid_line(&mut r_left)?;
    let mut cur_right = next_valid_line(&mut r_right)?;
    let mut last_ts: Option<u64> = None;
    let mut same_ts_seen: Vec<String> = Vec::new();
    while cur_left.is_some() || cur_right.is_some() {
        let take_left = match (&cur_left, &cur_right) {
            (Some((lt, _)), Some((rt, _))) => lt.cmp(rt) != Ordering::Greater,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let (ts, line) = if take_left {
            let item = cur_left.take();
            cur_left = next_valid_line(&mut r_left)?;
            match item {
                Some(pair) => pair,
                None => continue,
            }
        } else {
            let item = cur_right.take();
            cur_right = next_valid_line(&mut r_right)?;
            match item {
                Some(pair) => pair,
                None => continue,
            }
        };
        if last_ts != Some(ts) {
            last_ts = Some(ts);
            same_ts_seen.clear();
        }
        if !same_ts_seen.contains(&line) {
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\n")?;
            same_ts_seen.push(line);
        }
    }
    writer.flush()?;
    writer.into_inner().map_err(io::Error::from)?.sync_all()
}

fn merge_backups(source_backups: &Path, target_backups: &Path) -> io::Result<()> {
    reject_symlink(source_backups)?;
    ensure_private_dir(target_backups)?;
    for entry in fs::read_dir(source_backups)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            continue;
        }
        if src_path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = src_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(dest) = backup_destination(target_backups, &src_path, meta.len(), stem)? {
            atomic_copy_file(&src_path, &dest)?;
        }
    }
    Ok(())
}

fn backup_destination(
    target_backups: &Path,
    src_path: &Path,
    src_len: u64,
    stem: &str,
) -> io::Result<Option<std::path::PathBuf>> {
    let mut index = 1u64;
    let mut src_hash: Option<[u8; 32]> = None;
    loop {
        let name = if index == 1 {
            format!("{stem}.jsonl")
        } else {
            format!("{stem}-{index}.jsonl")
        };
        let candidate = target_backups.join(name);
        let Ok(meta) = fs::symlink_metadata(&candidate) else {
            return Ok(Some(candidate));
        };
        if meta.is_file() && !is_reparse_or_symlink(&meta) && meta.len() == src_len {
            let expected = match src_hash {
                Some(h) => h,
                None => {
                    let h = sha256_file(src_path)?;
                    src_hash = Some(h);
                    h
                }
            };
            if sha256_file(&candidate)? == expected {
                return Ok(None);
            }
        }
        index += 1;
    }
}

fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = open_shared_read(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16_384];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

fn reconcile_version_file(source_logs: &Path, target_logs: &Path) -> io::Result<()> {
    let best = match (
        read_version_file(source_logs),
        read_version_file(target_logs),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(version) = best {
        write_version_file(target_logs, &version.to_string())?;
    }
    Ok(())
}
