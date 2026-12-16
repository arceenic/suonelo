use super::{
    artists::{artist_releases, artist_rows, has_at_least_artists},
    candidates::{Detail, Groups, IndexedRow},
    genres::genre_matches,
    rank::{Scores, Sort, SortKey, effective_date, order_keys, sort_activity},
    session::{Group, Snapshot, SnapshotGroups},
    tokens::{Match, RowTokens, matching_tokens},
};
use crate::{
    error::AppError,
    qobuz::search::{Id, Kind, Row},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Copy)]
pub(super) struct ReleaseView<'a> {
    pub(super) row: &'a Arc<Row>,
    pub(super) tokens: &'a RowTokens,
}

#[derive(Clone)]
pub(super) struct Catalog {
    pub(super) generation: u64,
    pub(super) query: String,
    pub(super) words: Vec<String>,
    pub(super) genres: HashSet<u32>,
    pub(super) sort: Sort,
    pub(super) groups: Groups,
    pub(super) relationships: HashMap<String, Arc<IndexedRow>>,
    pub(super) details: HashMap<Id, Detail>,
    pub(super) targeted: HashSet<Id>,
}

impl Catalog {
    pub(super) fn new(
        generation: u64,
        query: String,
        words: Vec<String>,
        genres: HashSet<u32>,
        sort: Sort,
    ) -> Self {
        Self {
            generation,
            query,
            words,
            genres,
            sort,
            groups: Groups::default(),
            relationships: HashMap::new(),
            details: HashMap::new(),
            targeted: HashSet::new(),
        }
    }

    pub(super) fn release_matches(&self, view: ReleaseView<'_>) -> Option<Match> {
        genre_matches(&self.genres, view.row.genre_id)
            .then(|| matching_tokens(&self.words, view.tokens, None))
            .flatten()
    }

    pub(super) fn releases(&self) -> HashMap<&str, ReleaseView<'_>> {
        let mut releases = HashMap::new();
        for track in self.groups[&Kind::Track].rows.values() {
            if let (Some(album), Some(tokens)) =
                (track.row.parent.as_ref(), track.parent_tokens.as_deref())
            {
                releases
                    .entry(album.key.id.as_str())
                    .or_insert(ReleaseView { row: album, tokens });
            }
        }
        for (id, entry) in &self.groups[&Kind::Album].rows {
            releases.insert(
                id.as_str(),
                ReleaseView {
                    row: &entry.row,
                    tokens: &entry.tokens,
                },
            );
        }
        for (id, entry) in &self.relationships {
            releases.insert(
                id.as_str(),
                ReleaseView {
                    row: &entry.row,
                    tokens: &entry.tokens,
                },
            );
        }
        releases
    }

    pub(super) fn lookup_artwork(&self, key: &Id) -> Option<&str> {
        self.details
            .get(key)
            .and_then(|detail| detail.row.row.artwork.as_deref())
            .or_else(|| {
                self.groups[&key.kind]
                    .rows
                    .get(&key.id)
                    .and_then(|row| row.row.artwork.as_deref())
            })
            .or_else(|| {
                self.details.values().find_map(|detail| {
                    detail
                        .pages
                        .rows
                        .get(&key.id)
                        .filter(|row| row.row.key == *key)
                        .and_then(|row| row.row.artwork.as_deref())
                })
            })
            .or_else(|| {
                if key.kind != Kind::Album {
                    return None;
                }
                self.relationships
                    .get(&key.id)
                    .and_then(|e| e.row.artwork.as_deref())
                    .or_else(|| {
                        self.groups[&Kind::Track].rows.values().find_map(|track| {
                            track
                                .row
                                .parent
                                .as_ref()
                                .filter(|album| album.key.id == key.id)
                                .and_then(|album| album.artwork.as_deref())
                        })
                    })
            })
    }

    pub(super) fn ordered_views<'a>(
        &self,
        views: impl IntoIterator<Item = ReleaseView<'a>>,
        scores: &Scores,
    ) -> Vec<Row> {
        let mut keyed = views
            .into_iter()
            .filter_map(|view| {
                let genre_id = view
                    .row
                    .parent
                    .as_ref()
                    .and_then(|album| album.genre_id)
                    .or(view.row.genre_id);
                if !genre_matches(&self.genres, genre_id) {
                    return None;
                }
                let relevance = matching_tokens(&self.words, view.tokens, None)?;
                Some(SortKey {
                    payload: view.row,
                    title_lower: &view.tokens.title_lower,
                    date: effective_date(view.row),
                    relevance,
                    activity: sort_activity(view.row, scores),
                    id: &view.row.key.id,
                })
            })
            .collect::<Vec<_>>();
        order_keys(&mut keyed, self.sort);
        keyed
            .into_iter()
            .map(|entry| (**entry.payload).clone())
            .collect()
    }

    pub(super) fn has_at_least(&self, kind: Kind, needed: usize) -> bool {
        let mut count = 0;
        match kind {
            Kind::Album => self.releases().into_values().any(|album| {
                let matched = genre_matches(&self.genres, album.row.genre_id)
                    && matching_tokens(&self.words, album.tokens, None).is_some();
                if matched {
                    count += 1;
                }
                matched && count >= needed
            }),
            Kind::Track => {
                let albums = self.releases();
                self.groups[&Kind::Track].rows.values().any(|track| {
                    let resolved = track.row.release.as_deref().and_then(|id| albums.get(id));
                    let genre_id = resolved
                        .and_then(|album| album.row.genre_id)
                        .or_else(|| track.row.parent.as_ref().and_then(|a| a.genre_id))
                        .or(track.row.genre_id);
                    let parent_tokens = resolved
                        .map(|album| album.tokens)
                        .or(track.parent_tokens.as_deref());
                    let matched = genre_matches(&self.genres, genre_id)
                        && matching_tokens(&self.words, &track.tokens, parent_tokens).is_some();
                    if matched {
                        count += 1;
                    }
                    matched && count >= needed
                })
            }
            Kind::Artist => has_at_least_artists(self, needed),
        }
    }

    fn track_rows(&self, scores: &Scores) -> Vec<Row> {
        let albums = self.releases();
        let mut keyed = self.groups[&Kind::Track]
            .rows
            .values()
            .filter_map(|track| {
                let resolved = track
                    .row
                    .release
                    .as_deref()
                    .and_then(|id| albums.get(id))
                    .copied();
                let genre_id = resolved
                    .and_then(|album| album.row.genre_id)
                    .or_else(|| track.row.parent.as_ref().and_then(|a| a.genre_id))
                    .or(track.row.genre_id);
                if !genre_matches(&self.genres, genre_id) {
                    return None;
                }
                let parent_tokens = resolved
                    .map(|album| album.tokens)
                    .or(track.parent_tokens.as_deref());
                let relevance = matching_tokens(&self.words, &track.tokens, parent_tokens)?;
                let date = resolved
                    .and_then(|album| album.row.date.as_deref())
                    .or_else(|| effective_date(&track.row));
                Some(SortKey {
                    payload: (track, resolved),
                    title_lower: &track.tokens.title_lower,
                    date,
                    relevance,
                    activity: sort_activity(&track.row, scores),
                    id: &track.row.key.id,
                })
            })
            .collect::<Vec<_>>();
        order_keys(&mut keyed, self.sort);
        keyed
            .into_iter()
            .map(|entry| {
                let (track, resolved) = entry.payload;
                let mut row = (*track.row).clone();
                if let Some(album) = resolved {
                    row.parent = Some(Arc::clone(album.row));
                    row.genre_id = album.row.genre_id.or(row.genre_id);
                }
                row
            })
            .collect()
    }

    pub(super) fn rows(&self, kind: Kind, scores: &Scores) -> Vec<Row> {
        match kind {
            Kind::Album => self.ordered_views(self.releases().into_values(), scores),
            Kind::Track => self.track_rows(scores),
            Kind::Artist => artist_rows(self, scores),
        }
    }

    pub(super) fn detail_rows(&self, key: &Id, scores: &Scores) -> Vec<Row> {
        if key.kind == Kind::Artist {
            return self.ordered_views(artist_releases(self, &key.id).into_values(), scores);
        }
        let Some(detail) = self.details.get(key) else {
            return Vec::new();
        };
        let mut rows = detail
            .pages
            .rows
            .values()
            .map(|entry| (*entry.row).clone())
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            (
                a.disc.unwrap_or(u32::MAX),
                a.number.unwrap_or(u32::MAX),
                &a.key.id,
            )
                .cmp(&(
                    b.disc.unwrap_or(u32::MAX),
                    b.number.unwrap_or(u32::MAX),
                    &b.key.id,
                ))
        });
        rows
    }

    pub(super) fn page_source(&self, kind: Kind) -> Kind {
        if kind == Kind::Artist
            && self.groups[&kind].cursor.is_none()
            && self.groups[&kind].error.is_none()
        {
            return Kind::Album;
        }
        kind
    }

    pub(super) fn snapshot(
        &self,
        scores: &Scores,
        history: usize,
        history_error: Option<AppError>,
    ) -> Snapshot {
        let [album, track, artist] = Kind::ALL.map(|kind| {
            let rows = self.rows(kind, scores);
            let coverage = &self.groups[&self.page_source(kind)];
            Group {
                count: rows.len(),
                rows,
                cursor: coverage.cursor.clone(),
                limited: coverage.limited,
                error: coverage.error.clone(),
                provider_total: self.groups[&kind].total,
            }
        });
        Snapshot {
            generation: self.generation,
            groups: SnapshotGroups([album, track, artist]),
            history,
            history_error,
        }
    }
}
