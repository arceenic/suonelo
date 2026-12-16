use super::{rank::Scores, recent::RecentSearch, session::stale};
use crate::{
    app::App,
    error::Result,
    qobuz::search::{Kind, Row, sanitize_query},
};
use serde::Serialize;
use std::{borrow::Cow, collections::HashSet};
use unicode_normalization::UnicodeNormalization;

const MAX_RECENT_SUGGESTIONS: usize = 3;
const MAX_CATALOG_SUGGESTIONS: usize = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SuggestionKind {
    Recent,
    Album,
    Track,
    Artist,
}

impl From<Kind> for SuggestionKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Album => Self::Album,
            Kind::Track => Self::Track,
            Kind::Artist => Self::Artist,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub value: String,
    pub byline: Option<String>,
    pub kind: SuggestionKind,
}

fn nfc_lower_cow(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        if text.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        }
    } else {
        Cow::Owned(
            text.nfc()
                .collect::<String>()
                .to_lowercase()
                .nfc()
                .collect(),
        )
    }
}

pub(crate) fn sanitize_suggest_query(raw: &str) -> Option<String> {
    let cleaned = sanitize_query(raw)?;
    if cleaned.is_ascii() {
        (cleaned.len() >= 2).then_some(cleaned)
    } else {
        let normalized: String = cleaned.nfc().collect();
        (normalized.chars().count() >= 2).then_some(normalized)
    }
}

fn row_activity(item: &Row, scores: &Scores) -> (i64, i64) {
    let artist_id = if item.key.kind == Kind::Artist {
        Some(&item.key.id)
    } else {
        item.primary_credit.as_ref()
    };
    artist_id
        .and_then(|id| scores.get(id))
        .copied()
        .unwrap_or_default()
}

fn collect_recent_suggestions(
    key: &str,
    recents: &[RecentSearch],
    seen: &mut HashSet<String>,
    out: &mut Vec<Suggestion>,
) {
    let mut matched: Vec<(bool, usize, &RecentSearch, Cow<'_, str>)> = recents
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let folded = nfc_lower_cow(&item.query);
            folded
                .contains(key)
                .then_some((folded.starts_with(key), idx, item, folded))
        })
        .collect();
    matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, _, item, folded) in matched.into_iter().take(MAX_RECENT_SUGGESTIONS) {
        if !seen.contains(folded.as_ref()) {
            seen.insert(folded.into_owned());
            out.push(Suggestion {
                value: item.query.clone(),
                byline: None,
                kind: SuggestionKind::Recent,
            });
        }
    }
}

pub(crate) fn blend_suggestions(
    query: &str,
    recents: &[RecentSearch],
    catalog: Vec<Row>,
    scores: &Scores,
) -> Vec<Suggestion> {
    let key = nfc_lower_cow(query);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_recent_suggestions(key.as_ref(), recents, &mut seen, &mut out);

    let mut ranked: Vec<((i64, i64), u8, usize, Row)> = catalog
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let folded = nfc_lower_cow(&item.title);
            let tier = if folded.starts_with(key.as_ref()) {
                2
            } else if folded.contains(key.as_ref()) {
                1
            } else {
                0
            };
            (row_activity(&item, scores), tier, idx, item)
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut added_catalog = 0;
    for (_, _, _, item) in ranked {
        if added_catalog >= MAX_CATALOG_SUGGESTIONS {
            break;
        }
        let folded = nfc_lower_cow(&item.title);
        if !seen.contains(folded.as_ref()) {
            seen.insert(folded.into_owned());
            let byline = (item.key.kind != Kind::Artist)
                .then_some(item.byline)
                .flatten();
            out.push(Suggestion {
                value: item.title,
                byline,
                kind: item.key.kind.into(),
            });
            added_catalog += 1;
        }
    }
    out
}

pub async fn suggest(app: &App, sequence: u64, query: String) -> Result<Vec<Suggestion>> {
    let (stop, account) = {
        let mut state = app.state();
        state.ensure_open()?;
        let stop = state.search.start_suggest(sequence)?;
        (stop, state.account.clone())
    };
    let Some(sanitized) = sanitize_suggest_query(&query) else {
        return Ok(Vec::new());
    };
    let recents = app.storage.list_recent_searches().unwrap_or_default();
    let Some(account) = account else {
        app.state().search.check_suggest(sequence)?;
        return Ok(blend_suggestions(
            &sanitized,
            &recents,
            Vec::new(),
            &Scores::new(),
        ));
    };
    let candidates = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(stale()),
        result = app.qobuz.suggest_catalog_candidates(&sanitized, &account) => result.unwrap_or_default(),
    };
    let scores = app
        .storage
        .search_scores()
        .map(|(scores, _)| scores)
        .unwrap_or_default();
    app.state().search.check_suggest(sequence)?;
    Ok(blend_suggestions(&sanitized, &recents, candidates, &scores))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qobuz::search::row;
    use serde_json::json;

    #[test]
    fn blends_prefix_recents_and_activity_boosted_catalog_without_duplicates() {
        let recents = vec![
            RecentSearch {
                query: "Blue Note Classics".into(),
                used_at_us: 40,
            },
            RecentSearch {
                query: "Midnight Blue".into(),
                used_at_us: 30,
            },
            RecentSearch {
                query: "Blue Train".into(),
                used_at_us: 20,
            },
            RecentSearch {
                query: "Blue Miles".into(),
                used_at_us: 10,
            },
        ];
        let catalog = vec![
            row(Kind::Album, &json!({"id": "a1", "title": "Blue Train", "artist": {"id": 10, "name": "John Coltrane"}}), None).unwrap(),
            row(Kind::Album, &json!({"id": "a2", "title": "Blue Moods", "artist": {"id": 11, "name": "Miles Davis"}}), None).unwrap(),
            row(Kind::Track, &json!({"id": 201, "title": "Blue in Green", "performer": {"id": 20, "name": "Bill Evans"}, "album": {"id": "a3", "title": "Kind of Blue", "artist": {"id": 20, "name": "Bill Evans"}}}), None).unwrap(),
            row(Kind::Artist, &json!({"id": 30, "name": "Blue Öyster Cult"}), None).unwrap(),
            row(Kind::Album, &json!({"id": "a4", "title": "Blueberry Hill", "artist": {"id": 12, "name": "Fats Domino"}}), None).unwrap(),
            row(Kind::Album, &json!({"id": "a5", "title": "Bluebird", "artist": {"id": 13, "name": "Wings"}}), None).unwrap(),
            row(Kind::Album, &json!({"id": "a6", "title": "Blue Horizon", "artist": {"id": 14, "name": "Fleetwood"}}), None).unwrap(),
        ];
        let scores = Scores::from([("20".into(), (2, 100))]);
        let blended = blend_suggestions("blue", &recents, catalog, &scores);

        // Up to 3 recents: prefix matches ("Blue Note Classics", "Blue Train", "Blue Miles") beat substring ("Midnight Blue").
        let recent_vals: Vec<_> = blended
            .iter()
            .filter(|s| s.kind == SuggestionKind::Recent)
            .map(|s| s.value.as_str())
            .collect();
        assert_eq!(
            recent_vals,
            ["Blue Note Classics", "Blue Train", "Blue Miles"]
        );

        // Up to 5 catalog completions; "Blue Train" deduplicated; "Blue in Green" (artist 20 boosted) leads catalog items.
        let catalog_items: Vec<_> = blended
            .iter()
            .filter(|s| s.kind != SuggestionKind::Recent)
            .collect();
        assert_eq!(catalog_items.len(), 5);
        assert_eq!(catalog_items[0].value, "Blue in Green");
        assert_eq!(catalog_items[0].kind, SuggestionKind::Track);
        assert!(!catalog_items.iter().any(|s| s.value == "Blue Train"));
    }

    #[test]
    fn sanitizes_and_clamps_queries_and_cancels_prior_sequences() {
        assert!(sanitize_suggest_query(" \x07a\n ").is_none());
        let long = format!("  \x00{}\x1f  ", "x".repeat(600));
        let sanitized = sanitize_suggest_query(&long).unwrap();
        assert_eq!(sanitized.chars().count(), 512);
        assert!(!sanitized.chars().any(char::is_control));
        assert_eq!(
            sanitize_suggest_query("Cafe\u{0301}").as_deref(),
            Some("Caf\u{00e9}")
        );

        let mut session = super::super::Session::default();
        let t1 = session.start_suggest(1).unwrap();
        let t2 = session.start_suggest(2).unwrap();
        let t3 = session.start_suggest(3).unwrap();
        assert!(t1.is_cancelled());
        assert!(t2.is_cancelled());
        assert!(!t3.is_cancelled());
        assert!(session.check_suggest(2).is_err());
        assert!(session.check_suggest(3).is_ok());
    }

    #[tokio::test]
    async fn unauthenticated_suggest_returns_local_recent_matches_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
        app.storage
            .with_db(|db| {
                crate::search::recent::migrate(db).map_err(crate::error::AppError::database)
            })
            .unwrap();
        app.storage.record_recent_search("Radiohead").unwrap();
        let result = suggest(&app, 1, "rad".into()).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].value, "Radiohead");
        assert_eq!(result[0].kind, SuggestionKind::Recent);
        app.shutdown().await;
    }
}
