use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(super) fn validate_container(path: &Path, ext: &str) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|e| format!("Cannot open '{}': {e}", path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Cannot inspect '{}': {e}", path.display()))?
        .len();
    if file_len == 0 {
        return Err(format!("'{}' is empty (0 bytes).", path.display()));
    }
    let mut header = [0_u8; 64];
    let n = file
        .read(&mut header)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let head = &header[..n];
    match ext {
        "wav" => validate_wav_container(path, &mut file, head, file_len),
        "m4a" => {
            if head.len() < 12 || &head[4..8] != b"ftyp" {
                return Err(format!(
                    "'{}' does not have a valid M4A/MP4 ftyp header.",
                    path.display()
                ));
            }
            Ok(())
        }
        _ => Err(format!("Unsupported macOS ExtAudio extension '.{ext}'.")),
    }
}

fn validate_wav_container(
    path: &Path,
    file: &mut File,
    head: &[u8],
    file_len: u64,
) -> Result<(), String> {
    if head.len() < 44 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(format!(
            "'{}' does not have a valid RIFF WAVE header.",
            path.display()
        ));
    }
    let riff_declared = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]])) + 8;
    if riff_declared > file_len {
        return Err(format!(
            "'{}' is truncated (RIFF declares {riff_declared} bytes, file has {file_len} bytes).",
            path.display()
        ));
    }
    let mut offset = 12_u64;
    let mut found_fmt = false;
    let mut found_data = false;
    while offset + 8 <= file_len {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Failed seeking WAV '{}': {e}", path.display()))?;
        let mut chdr = [0_u8; 8];
        file.read_exact(&mut chdr)
            .map_err(|e| format!("Truncated WAV chunk header in '{}': {e}", path.display()))?;
        let id = &chdr[0..4];
        let size = u64::from(u32::from_le_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]));
        let payload_start = offset + 8;
        let payload_end = payload_start
            .checked_add(size)
            .ok_or_else(|| format!("Corrupt WAV chunk size in '{}'.", path.display()))?;
        if payload_end > file_len {
            return Err(format!(
                "'{}' is truncated (chunk '{}' needs {size} bytes, only {} remain).",
                path.display(),
                String::from_utf8_lossy(id),
                file_len - payload_start
            ));
        }
        if id == b"fmt " {
            if size < 16 {
                return Err(format!(
                    "Invalid WAV fmt chunk size ({size}) in '{}'.",
                    path.display()
                ));
            }
            found_fmt = true;
        } else if id == b"data" {
            if size == 0 {
                return Err(format!("WAV '{}' has an empty data chunk.", path.display()));
            }
            found_data = true;
            break;
        }
        offset = payload_end + (size % 2);
    }
    if !found_fmt || !found_data {
        return Err(format!(
            "WAV '{}' is missing required fmt or data chunk.",
            path.display()
        ));
    }
    Ok(())
}
