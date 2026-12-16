use std::{collections::BTreeMap, path::PathBuf};

use super::super::{DeliveredQuality, MediaError};

const TOKENS: &[&str] = &[
    "artist",
    "album artist",
    "track title",
    "track number",
    "year",
    "album name",
    "album version",
    "album id",
    "target quality",
    "bit depth",
    "sampling rate",
    "genre",
    "disc number",
];

#[derive(Debug)]
pub(super) enum Part {
    Text(String),
    Token(&'static str),
    Optional(Vec<Part>),
}

#[derive(Debug)]
pub(super) struct OutputTemplate {
    pub(super) folders: Vec<Vec<Part>>,
    pub(super) filename: Vec<Part>,
}

fn bad(message: &'static str) -> MediaError {
    MediaError::new("output_template", message, false)
}

fn resolve_token(raw: &str) -> Result<&'static str, MediaError> {
    let normalized = if raw == "album title" {
        "album name"
    } else {
        raw
    };
    TOKENS
        .iter()
        .copied()
        .find(|&candidate| candidate == normalized)
        .ok_or_else(|| bad("The output template contains an unknown metadata token."))
}

fn parts(input: &str, optional: bool) -> Result<Vec<Part>, MediaError> {
    let mut parts = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        // Brackets inside an optional group are literal output characters.
        let next = if optional {
            rest.find('%')
        } else {
            rest.find(['[', ']', '%'])
        }
        .unwrap_or(rest.len());
        if next > 0 {
            parts.push(Part::Text(rest[..next].to_owned()));
            rest = &rest[next..];
            continue;
        }
        let is_group = match rest.as_bytes()[0] {
            b'%' => false,
            b'[' if !optional => true,
            _ => return Err(bad("An optional group has an unmatched closing bracket.")),
        };
        let tail = &rest[1..];
        let (value, remainder) = if is_group {
            let mut depth = 1;
            let closing = tail.char_indices().find_map(|(index, character)| {
                match character {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(index)
            });
            let closing =
                closing.ok_or_else(|| bad("Close every output token and optional group."))?;
            (&tail[..closing], &tail[closing + 1..])
        } else {
            tail.split_once('%')
                .ok_or_else(|| bad("Close every output token and optional group."))?
        };
        if is_group {
            let children = self::parts(value, true)?;
            if !children.iter().any(|part| matches!(part, Part::Token(_))) {
                return Err(bad("An optional group needs at least one metadata token."));
            }
            parts.push(Part::Optional(children));
        } else {
            parts.push(Part::Token(resolve_token(value)?));
        }
        rest = remainder;
    }
    Ok(parts)
}

pub(super) fn parse_template(folder: &str, filename: &str) -> Result<OutputTemplate, MediaError> {
    if folder.len() + filename.len() > 4096 {
        return Err(bad("The output template is too long."));
    }
    if filename.trim().is_empty() || filename.contains(['/', '\\', ':']) {
        return Err(bad(
            "Enter a filename template without path separators or a drive letter.",
        ));
    }
    if folder.contains(':') {
        return Err(bad(
            "The folder template must be relative to the destination.",
        ));
    }
    let validate = |value: &str| {
        if matches!(value.trim(), "" | "." | "..") {
            return Err(bad(
                "Use nonempty relative path components without traversal.",
            ));
        }
        parts(value, false)
    };
    Ok(OutputTemplate {
        folders: if folder.is_empty() {
            Vec::new()
        } else {
            folder
                .split(['/', '\\'])
                .map(validate)
                .collect::<Result<_, _>>()?
        },
        filename: validate(filename)?,
    })
}

pub(super) fn render(parts: &[Part], values: &BTreeMap<&str, String>) -> String {
    render_with_album_identity(parts, values, true)
}

pub(super) fn render_with_album_identity(
    parts: &[Part],
    values: &BTreeMap<&str, String>,
    identity: bool,
) -> String {
    let mut output = String::new();
    for part in parts {
        match part {
            Part::Text(text) => output.push_str(text),
            Part::Token(key) => {
                if (identity || !matches!(*key, "album name" | "album id"))
                    && let Some(value) = values.get(*key)
                {
                    output.push_str(value);
                }
            }
            Part::Optional(children) => {
                if children.iter().all(|part| match part {
                    Part::Token(key) => values.get(*key).is_some_and(|v| !v.is_empty()),
                    _ => true,
                }) {
                    output.push_str(&render_with_album_identity(children, values, identity));
                }
            }
        }
    }
    output
}

pub(in crate::media) fn sanitize(component: &str, safe_mode: bool) -> String {
    let original = component.trim().trim_end_matches(['.', ' ']);
    if original.is_empty() {
        return String::new();
    }
    let mut safe = sanitize_filename::sanitize_with_options(
        original,
        sanitize_filename::Options {
            windows: true,
            truncate: false,
            replacement: if safe_mode { "" } else { "_" },
        },
    );
    if safe.len() > 220 {
        let end = safe.floor_char_boundary(220);
        safe.truncate(end);
    }
    safe.trim_end_matches(['.', ' ']).to_owned()
}

pub(super) fn has_token(parts: &[Part], name: &str) -> bool {
    parts.iter().any(|part| match part {
        Part::Token(token) => *token == name,
        Part::Optional(children) => has_token(children, name),
        _ => false,
    })
}

pub(super) fn render_folders(
    components: &[Vec<Part>],
    values: &BTreeMap<&str, String>,
    safe_mode: bool,
) -> PathBuf {
    let mut result = PathBuf::new();
    for component in components {
        let mut safe = sanitize(&render(component, values), safe_mode);
        if safe.is_empty()
            && component
                .iter()
                .any(|part| matches!(part, Part::Token(name) if *name == "album name"))
            && let Some(id) = values.get("album id")
        {
            safe = sanitize(id, safe_mode);
        }
        if !safe.is_empty() {
            result.push(safe);
        }
    }
    result
}

impl OutputTemplate {
    pub(super) fn filename(
        &self,
        values: &BTreeMap<&str, String>,
        quality: &DeliveredQuality,
        sequence: usize,
        safe_mode: bool,
    ) -> String {
        let mut name = sanitize(&render(&self.filename, values), safe_mode);
        let missing_track =
            !values.contains_key("track title") && !values.contains_key("track number");
        let uses_track =
            has_token(&self.filename, "track title") || has_token(&self.filename, "track number");
        if name.is_empty()
            || missing_track
                && uses_track
                && name.chars().all(|character| !character.is_alphanumeric())
        {
            name = format!("{:02}", sequence.max(1));
        }
        format!("{name}.{}", quality.format.extension())
    }
}
