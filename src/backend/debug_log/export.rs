use super::{
    DateRangePreset, DebugLogExportCountDto, DebugLogExportFilter, DebugLogExportResultDto,
    LogRecord, LogStatus,
    export_format::{write_entry, write_header},
    fs_util::{
        open_private_write_truncate, open_shared_read, reject_symlink, replace_file_atomically,
        temp_sibling_path,
    },
};
use crate::error::{AppError, Result};
use serde::Deserialize;
use std::{
    fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

#[cfg(test)]
pub(super) use super::export_format::format_utc_timestamp;

const MS_PER_DAY: u64 = 86_400_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LineProbe {
    ts_ms: u64,
    status: LogStatus,
}

struct ScanSummary {
    matched: Vec<(u64, usize)>,
    total_count: u64,
    skipped_corrupt_lines: u64,
}

struct CountingWriter<W> {
    inner: W,
    bytes: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn count_matching(
    master_path: &Path,
    filter: &DebugLogExportFilter,
    now_ms: u64,
) -> Result<DebugLogExportCountDto> {
    let scan = scan_matching_spans(master_path, filter, now_ms)?;
    Ok(DebugLogExportCountDto {
        matching_count: scan.matched.len() as u64,
        total_count: scan.total_count,
        skipped_corrupt_lines: scan.skipped_corrupt_lines,
    })
}

pub(super) fn export_to_txt(
    master_path: &Path,
    filter: &DebugLogExportFilter,
    destination: &Path,
    now_ms: u64,
    app_version: &str,
) -> Result<DebugLogExportResultDto> {
    validate_destination(destination)?;
    let _ = resolve_bounds(filter, now_ms)?;
    let scan = scan_matching_spans(master_path, filter, now_ms)?;
    let tmp = temp_sibling_path(destination).ok();
    let (mut file, used_tmp) = match &tmp {
        Some(path) => match open_private_write_truncate(path) {
            Ok(f) => (f, true),
            Err(_) => (open_dest_direct(destination)?, false),
        },
        None => (open_dest_direct(destination)?, false),
    };
    let write_res = write_export_body(&mut file, master_path, &scan, filter, now_ms, app_version);
    // Close the destination/temp handle before removing or renaming so Windows never sees an
    // active handle during atomic replacement or error cleanup.
    drop(file);
    let (exported_count, bytes_written) = match write_res {
        Ok(counts) => counts,
        Err(err) => {
            if used_tmp && let Some(path) = &tmp {
                let _ = fs::remove_file(path);
            }
            return Err(err);
        }
    };
    if used_tmp
        && let Some(path) = &tmp
        && let Err(err) = replace_file_atomically(path, destination)
    {
        let _ = fs::remove_file(path);
        return Err(io_export_err(err));
    }
    Ok(DebugLogExportResultDto {
        exported_count,
        bytes_written,
        path: destination.to_string_lossy().into_owned(),
    })
}

fn write_export_body(
    file: &mut fs::File,
    master_path: &Path,
    scan: &ScanSummary,
    filter: &DebugLogExportFilter,
    now_ms: u64,
    app_version: &str,
) -> Result<(u64, u64)> {
    let mut writer = CountingWriter {
        inner: BufWriter::new(file),
        bytes: 0,
    };
    let exported_count = scan.matched.len() as u64;
    write_header(
        &mut writer,
        filter,
        now_ms,
        app_version,
        exported_count,
        scan.skipped_corrupt_lines,
    )
    .map_err(io_export_err)?;
    if !scan.matched.is_empty() {
        let mut reader = open_shared_read(master_path).map_err(io_export_err)?;
        let mut buf = Vec::new();
        for &(offset, len) in scan.matched.iter().rev() {
            reader
                .seek(SeekFrom::Start(offset))
                .map_err(io_export_err)?;
            buf.resize(len, 0);
            reader.read_exact(&mut buf).map_err(io_export_err)?;
            if let Ok(record) = serde_json::from_slice::<LogRecord>(&buf) {
                write_entry(&mut writer, &record).map_err(io_export_err)?;
            }
        }
    }
    writer.flush().map_err(io_export_err)?;
    let bytes_written = writer.bytes;
    writer
        .inner
        .into_inner()
        .map_err(|e| io_export_err(io::Error::from(e)))?
        .sync_all()
        .map_err(io_export_err)?;
    Ok((exported_count, bytes_written))
}

fn open_dest_direct(destination: &Path) -> Result<fs::File> {
    open_private_write_truncate(destination).map_err(io_export_err)
}

fn validate_destination(destination: &Path) -> Result<()> {
    if !destination.is_absolute() {
        return Err(AppError::invalid(
            "debug_log",
            "Export destination must be an absolute path.",
        ));
    }
    if destination
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.trim().is_empty())
    {
        return Err(AppError::invalid(
            "debug_log",
            "Choose a valid filename for the exported log.",
        ));
    }
    let parent = destination.parent().ok_or_else(|| {
        AppError::invalid("debug_log", "Export destination has no parent folder.")
    })?;
    reject_symlink(parent).map_err(io_export_err)?;
    let meta = fs::symlink_metadata(parent).map_err(|_| {
        AppError::invalid("debug_log", "The export destination folder does not exist.")
    })?;
    if !meta.is_dir() {
        return Err(AppError::invalid(
            "debug_log",
            "The export destination parent must be a folder.",
        ));
    }
    reject_symlink(destination).map_err(io_export_err)?;
    Ok(())
}

fn resolve_bounds(
    filter: &DebugLogExportFilter,
    now_ms: u64,
) -> Result<(Option<u64>, Option<u64>)> {
    match filter.preset {
        DateRangePreset::AllTime => Ok((None, None)),
        DateRangePreset::Last24Hours => Ok((Some(now_ms.saturating_sub(MS_PER_DAY)), Some(now_ms))),
        DateRangePreset::Last7Days => {
            Ok((Some(now_ms.saturating_sub(7 * MS_PER_DAY)), Some(now_ms)))
        }
        DateRangePreset::Last30Days => {
            Ok((Some(now_ms.saturating_sub(30 * MS_PER_DAY)), Some(now_ms)))
        }
        DateRangePreset::Custom => {
            if let (Some(start), Some(end)) = (filter.start_ts_ms, filter.end_ts_ms)
                && start > end
            {
                return Err(AppError::invalid(
                    "debug_log",
                    "Start date must be on or before end date.",
                ));
            }
            Ok((filter.start_ts_ms, filter.end_ts_ms))
        }
    }
}

fn scan_matching_spans(
    master_path: &Path,
    filter: &DebugLogExportFilter,
    now_ms: u64,
) -> Result<ScanSummary> {
    let (start_bound, end_bound) = resolve_bounds(filter, now_ms)?;
    if !master_path.exists() {
        return Ok(ScanSummary {
            matched: Vec::new(),
            total_count: 0,
            skipped_corrupt_lines: 0,
        });
    }
    let file = open_shared_read(master_path).map_err(io_export_err)?;
    let snapshot_len = file.metadata().map_err(io_export_err)?.len();
    let mut reader = BufReader::new(file.take(snapshot_len));
    let mut matched = Vec::new();
    let mut total_count = 0u64;
    let mut skipped = 0u64;
    let mut offset = 0u64;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let read = reader.read_until(b'\n', &mut raw).map_err(io_export_err)?;
        if read == 0 {
            break;
        }
        let line_offset = offset;
        offset += read as u64;
        let trimmed_len = trim_line_end_len(&raw);
        let slice = &raw[..trimmed_len];
        if slice.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        match serde_json::from_slice::<LineProbe>(slice) {
            Ok(probe) => {
                total_count += 1;
                if status_selected(filter, probe.status)
                    && start_bound.is_none_or(|s| probe.ts_ms >= s)
                    && end_bound.is_none_or(|e| probe.ts_ms <= e)
                {
                    matched.push((line_offset, trimmed_len));
                }
            }
            Err(_) => skipped += 1,
        }
    }
    Ok(ScanSummary {
        matched,
        total_count,
        skipped_corrupt_lines: skipped,
    })
}

fn trim_line_end_len(buf: &[u8]) -> usize {
    let mut end = buf.len();
    while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    end
}

fn status_selected(filter: &DebugLogExportFilter, status: LogStatus) -> bool {
    match status {
        LogStatus::Info => filter.include_info,
        LogStatus::Warning => filter.include_warning,
        LogStatus::Error => filter.include_error,
    }
}

fn io_export_err(err: io::Error) -> AppError {
    AppError::new(
        "debug_log_export",
        "debug_log",
        format!("Could not export debug logs: {err}"),
        true,
    )
}
