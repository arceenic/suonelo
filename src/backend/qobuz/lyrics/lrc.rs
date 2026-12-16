use super::LyricsLine;

fn parse_timestamp_tag(input: &str) -> Option<(Option<i64>, usize)> {
    let bytes = input.as_bytes();
    if bytes.first().copied() != Some(b'[') {
        return None;
    }
    let mut idx = 1;
    let mins_start = idx;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    let mins_end = idx;
    if mins_end == mins_start || bytes.get(idx).copied() != Some(b':') {
        return None;
    }
    idx += 1;
    let secs_start = idx;
    if !bytes.get(idx).is_some_and(u8::is_ascii_digit)
        || !bytes.get(idx + 1).is_some_and(u8::is_ascii_digit)
    {
        return None;
    }
    idx += 2;
    let secs_end = idx;
    let mut frac_range: Option<(usize, usize)> = None;
    if bytes.get(idx).copied() == Some(b'.') {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && idx - frac_start < 3 && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
        frac_range = Some((frac_start, idx));
    }
    if bytes.get(idx).copied() != Some(b']') {
        return None;
    }
    let end = idx + 1;
    let ms = compute_timestamp_ms(
        &input[mins_start..mins_end],
        &input[secs_start..secs_end],
        frac_range.map(|(s, e)| &input[s..e]),
    );
    Some((ms, end))
}

fn compute_timestamp_ms(mins_str: &str, secs_str: &str, frac_str: Option<&str>) -> Option<i64> {
    let mins: i64 = mins_str.parse().ok()?;
    let secs: i64 = secs_str.parse().ok()?;
    if secs >= 60 {
        return None;
    }
    let frac_ms = match frac_str {
        Some(text) => {
            let val: i64 = text.parse().ok()?;
            match text.len() {
                1 => val * 100,
                2 => val * 10,
                3 => val,
                _ => return None,
            }
        }
        None => 0,
    };
    mins.checked_mul(60)?
        .checked_add(secs)?
        .checked_mul(1_000)?
        .checked_add(frac_ms)
}

fn parse_leading_timestamps<'a>(mut rest: &'a str, timestamps: &mut Vec<i64>) -> &'a str {
    loop {
        let candidate = rest.trim_start();
        let Some((ms_opt, len)) = parse_timestamp_tag(candidate) else {
            break;
        };
        if let Some(ms) = ms_opt {
            timestamps.push(ms);
        }
        rest = &candidate[len..];
    }
    rest
}

/// Returns `Some(Some(offset))` for `[offset: ...]`, `Some(None)` for other `[tag: ...]` metadata,
/// and `None` when the line is not a metadata tag.
fn parse_meta_tag(trimmed: &str) -> Option<Option<i64>> {
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?;
    let (tag, value) = inner.split_once(':')?;
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphabetic()) || value.contains(']') {
        return None;
    }
    if tag.eq_ignore_ascii_case("offset") {
        return Some(value.trim().parse::<i64>().ok());
    }
    Some(None)
}

fn finalize_lines(
    timed_lines: Vec<(i64, String)>,
    plain_lines: Vec<String>,
    offset_ms: i64,
) -> (bool, Vec<LyricsLine>) {
    if !timed_lines.is_empty() {
        let mut lines: Vec<LyricsLine> = timed_lines
            .into_iter()
            .map(|(ms, text)| LyricsLine {
                start_ms: Some(ms.saturating_add(offset_ms).clamp(0, i64::from(u32::MAX)) as u32),
                text,
            })
            .collect();
        lines.sort_by_key(|line| line.start_ms);
        (true, lines)
    } else {
        let lines = plain_lines
            .into_iter()
            .map(|text| LyricsLine {
                start_ms: None,
                text,
            })
            .collect();
        (false, lines)
    }
}

/// Parse LRC (timed or plain) lyrics in a single pass without regex or line-ending copies.
pub fn parse_lrc(text: &str) -> (bool, Vec<LyricsLine>) {
    let source = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut offset_ms: i64 = 0;
    let mut timed_lines: Vec<(i64, String)> = Vec::new();
    let mut plain_lines: Vec<String> = Vec::new();
    let mut timestamps: Vec<i64> = Vec::new();

    for raw_line in source.split(['\n', '\r']) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        timestamps.clear();
        let rest = parse_leading_timestamps(trimmed, &mut timestamps);
        if !timestamps.is_empty() {
            let body = rest.trim();
            if !body.is_empty() {
                for &ms in &timestamps {
                    timed_lines.push((ms, body.to_owned()));
                }
            }
            continue;
        }
        if let Some(parsed_offset) = parse_meta_tag(trimmed) {
            if let Some(offset) = parsed_offset {
                offset_ms = offset;
            }
            continue;
        }
        plain_lines.push(trimmed.to_owned());
    }

    finalize_lines(timed_lines, plain_lines, offset_ms)
}
