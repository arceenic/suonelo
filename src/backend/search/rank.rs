pub(super) use super::tokens::{Match, words};
#[cfg(test)]
pub(super) use super::tokens::{fold_title_cow, matching};
use crate::qobuz::search::{Kind, Row};
use serde::Deserialize;
use std::{cmp::Ordering, collections::HashMap};

#[derive(Clone, Copy, Debug, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Relevance,
    NameAsc,
    NameDesc,
    Date,
}

pub type Scores = HashMap<String, (i64, i64)>;

fn natural_lower(a: &str, b: &str) -> Ordering {
    fn chunks(mut input: &str) -> impl Iterator<Item = &str> {
        std::iter::from_fn(move || {
            let digit = input.as_bytes().first()?.is_ascii_digit();
            let end = input
                .char_indices()
                .find(|(_, ch)| ch.is_ascii_digit() != digit)
                .map_or(input.len(), |(index, _)| index);
            let (chunk, remaining) = input.split_at(end);
            input = remaining;
            Some(chunk)
        })
    }
    let mut left = chunks(a);
    let mut right = chunks(b);
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) => {
                let comparison =
                    if a.as_bytes()[0].is_ascii_digit() && b.as_bytes()[0].is_ascii_digit() {
                        let a = a.trim_start_matches('0');
                        let b = b.trim_start_matches('0');
                        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
                    } else {
                        a.cmp(b)
                    };
                if comparison != Ordering::Equal {
                    return comparison;
                }
            }
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
        }
    }
}

pub(super) fn sort_activity(row: &Row, scores: &Scores) -> (i64, i64) {
    let id = if row.key.kind == Kind::Artist {
        Some(&row.key.id)
    } else {
        row.primary_credit.as_ref()
    };
    id.and_then(|id| scores.get(id))
        .copied()
        .unwrap_or_default()
}

pub(super) fn effective_date(row: &Row) -> Option<&str> {
    row.parent
        .as_ref()
        .and_then(|parent| parent.date.as_deref())
        .or(row.date.as_deref())
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub struct Ranked<'a> {
    pub row: &'a Row,
    pub relevance: Match,
    pub date: Option<&'a str>,
}

#[cfg(test)]
impl<'a> Ranked<'a> {
    pub fn new(row: &'a Row, relevance: Match) -> Self {
        Self {
            row,
            relevance,
            date: effective_date(row),
        }
    }
}

pub(super) struct SortKey<'a, T> {
    pub(super) payload: T,
    pub(super) title_lower: &'a str,
    pub(super) date: Option<&'a str>,
    pub(super) relevance: Match,
    pub(super) activity: (i64, i64),
    pub(super) id: &'a str,
}

pub(super) fn order_keys<T>(rows: &mut [SortKey<'_, T>], sort: Sort) {
    rows.sort_by(|a, b| {
        b.activity
            .cmp(&a.activity)
            .then_with(|| match sort {
                Sort::Relevance => b
                    .relevance
                    .cmp(&a.relevance)
                    .then_with(|| natural_lower(a.title_lower, b.title_lower)),
                Sort::NameAsc => natural_lower(a.title_lower, b.title_lower),
                Sort::NameDesc => natural_lower(b.title_lower, a.title_lower),
                Sort::Date => b
                    .date
                    .cmp(&a.date)
                    .then_with(|| natural_lower(a.title_lower, b.title_lower)),
            })
            .then_with(|| a.id.cmp(b.id))
    });
}

#[cfg(test)]
pub fn order(rows: &mut [Ranked<'_>], sort: Sort, scores: &Scores) {
    let titles: Vec<_> = rows
        .iter()
        .map(|item| fold_title_cow(&item.row.title))
        .collect();
    let mut keyed: Vec<_> = rows
        .iter()
        .zip(&titles)
        .map(|(&item, title)| SortKey {
            payload: item,
            title_lower: title.as_ref(),
            date: item.date,
            relevance: item.relevance,
            activity: sort_activity(item.row, scores),
            id: &item.row.key.id,
        })
        .collect();
    order_keys(&mut keyed, sort);
    for (dst, entry) in rows.iter_mut().zip(keyed) {
        *dst = entry.payload;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tokens::{RowTokens, matching_tokens, synthetic_artist_match};
    use super::*;
    use crate::qobuz::search::row;
    use serde_json::json;

    fn album(id: &str, title: &str, artist: &str, artist_id: u64) -> Row {
        row(
            Kind::Album,
            &json!({"id":id,"title":title,"artist":{"id":artist_id,"name":artist}}),
            None,
        )
        .unwrap()
    }

    #[test]
    fn widths_latin_marks_other_scripts_and_prefixes() {
        assert_eq!(words("Ｂｅｙｏｎｃé—Ⅳ"), ["beyonce", "iv"]);
        assert_ne!(words("عَرَب"), words("عرب"));
        assert_ne!(words("か\u{3099}"), words("か"));
        let candidate = album("01", "Lunar Landscape", "Ensemble", 1);
        assert!(matching(&words("lun ens"), &candidate).is_some());
        assert!(matching(&words("lu"), &candidate).is_none());
        assert!(matching(&words("lu"), &album("2", "Lu", "Ensemble", 1)).is_some());
    }

    #[test]
    fn credit_tie_break_keeps_exact_title_and_activity_precedence() {
        let credited = album("01", "Petal", "Ariana Grande", 1);
        let karaoke = album(
            "02",
            "Petal (Originally Performed by Ariana Grande)",
            "Karaoke Band",
            2,
        );
        let exact = album("03", "Petal Ariana", "Someone Else", 3);
        let query = words("petal ariana");
        let mut rows = [&karaoke, &credited, &exact]
            .map(|row| Ranked::new(row, matching(&query, row).unwrap()));
        order(&mut rows, Sort::Relevance, &Scores::new());
        assert_eq!(
            rows.map(|item| item.row.key.id.as_str()),
            ["03", "01", "02"]
        );
        for mode in [Sort::Relevance, Sort::NameAsc, Sort::NameDesc, Sort::Date] {
            let mut rows = [&karaoke, &credited, &exact]
                .map(|row| Ranked::new(row, matching(&query, row).unwrap()));
            order(
                &mut rows,
                mode,
                &Scores::from([("1".into(), (2, 1)), ("3".into(), (1, 2))]),
            );
            assert_eq!(rows[0].row.key.id, "01");
        }
    }

    #[test]
    fn pretokenized_matching_matches_unicode_and_synthetic_credits() {
        let row_data = row(
            Kind::Album,
            &json!({"id":"01","title":"Ｂｅｙｏｎｃé IV","artist":{"id":7,"name":"José Núñez"}}),
            None,
        )
        .unwrap();
        let tokens = RowTokens::new(&row_data);
        let q = words("beyonce jose");
        assert_eq!(matching(&q, &row_data), matching_tokens(&q, &tokens, None));
        let artist_q = words("jos");
        assert!(synthetic_artist_match(&artist_q, &tokens, 0, &[]).is_some());
    }
}
