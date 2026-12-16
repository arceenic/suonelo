use super::super::{QobuzError, f64_value, nonempty, u32_value};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

static EXTRAS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(re-?master(ed)?|anniversary|deluxe|live|collector|demo|expanded|remix|acoustic|instrumental|edition)\b",
    )
    .expect("valid edition extras regex")
});
static BRACKETS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\(\[][^()\[\]]*[\)\]]").expect("valid bracket strip regex"));

pub(super) fn is_album_release(album: &Value) -> bool {
    album["release_type"] == "album" && album["artist"]["name"] != "Various Artists"
}

pub(super) fn filtered_releases() -> QobuzError {
    QobuzError::new(
        "release_filtered",
        "No matching album releases. Check Limited to album releases and use Download again to rebuild the selection.",
        false,
    )
}

fn edition_rank(album: &Value) -> (u32, f64, bool, &str) {
    let title = album["title"].as_str().unwrap_or("");
    let version = album["version"].as_str().unwrap_or("");
    let has_extra = EXTRAS_RE.is_match(title) || EXTRAS_RE.is_match(version);
    (
        u32_value(&album["maximum_bit_depth"]).unwrap_or_default(),
        f64_value(&album["maximum_sampling_rate"]).unwrap_or_default(),
        !has_extra,
        album["release_date_original"].as_str().unwrap_or(""),
    )
}

pub(super) fn best_artist_editions(resource: &Value, entries: Vec<Value>) -> Vec<Value> {
    let primary_artist = nonempty(&resource["name"])
        .or_else(|| nonempty(&resource["artist"]["name"]))
        .or_else(|| {
            entries
                .first()
                .and_then(|entry| nonempty(&entry["artist"]["name"]))
        })
        .map(str::to_owned);
    let mut groups: Vec<(Vec<char>, Value)> = Vec::new();
    let mut exact = HashMap::new();
    for entry in entries {
        if primary_artist
            .as_deref()
            .zip(nonempty(&entry["artist"]["name"]))
            .is_some_and(|(primary, actual)| primary != actual)
        {
            continue;
        }
        let raw_title = nonempty(&entry["title"]).unwrap_or_default();
        let title: Vec<char> = BRACKETS_RE
            .replace_all(raw_title, "")
            .trim()
            .to_lowercase()
            .chars()
            .collect();
        let group = if title.is_empty() {
            None
        } else {
            exact.get(&title).copied().or_else(|| {
                groups
                    .iter()
                    .position(|(base, _)| similar_titles(base, &title))
            })
        };
        if let Some(group) = group {
            exact.insert(title, group);
            let current = &mut groups[group].1;
            if edition_rank(&entry) > edition_rank(current) {
                *current = entry;
            }
        } else {
            if !title.is_empty() {
                exact.insert(title.clone(), groups.len());
            }
            groups.push((title, entry));
        }
    }
    groups.into_iter().map(|(_, album)| album).collect()
}

fn similar_titles(left: &[char], right: &[char]) -> bool {
    let total = left.len() + right.len();
    let required = (total * 9).div_ceil(20);
    if left.len().min(right.len()) < required || total > 1024 {
        return false;
    }

    // SequenceMatcher counts the longest contiguous match, then matches on either side.
    let mut regions = vec![(left, right)];
    let mut matches = 0;
    while let Some((a, b)) = regions.pop() {
        let mut row = vec![0; b.len() + 1];
        let (mut start_a, mut start_b, mut longest) = (0, 0, 0);
        for (i, character) in a.iter().enumerate() {
            let mut previous = 0;
            for (j, candidate) in b.iter().enumerate() {
                let count = if character == candidate {
                    previous + 1
                } else {
                    0
                };
                previous = std::mem::replace(&mut row[j + 1], count);
                if count > longest {
                    (start_a, start_b, longest) = (i + 1 - count, j + 1 - count, count);
                }
            }
        }
        if longest == 0 {
            continue;
        }
        matches += longest;
        if matches >= required {
            return true;
        }
        if start_a > 0 && start_b > 0 {
            regions.push((&a[..start_a], &b[..start_b]));
        }
        if start_a + longest < a.len() && start_b + longest < b.len() {
            regions.push((&a[start_a + longest..], &b[start_b + longest..]));
        }
    }
    false
}
