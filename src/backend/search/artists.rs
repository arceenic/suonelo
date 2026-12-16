use super::{
    catalog::{Catalog, ReleaseView},
    genres::genre_matches,
    rank::{Match, Scores, Sort, SortKey, order_keys},
    tokens::{artist_match_tokens, fold_title_cow, synthetic_artist_match},
};
use crate::qobuz::search::{Credit, Id, Kind, Row};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Copy)]
struct RelatedRelease<'a> {
    max_match: Match,
    max_date: Option<&'a str>,
}

enum ArtistRef<'a> {
    Direct(&'a Row),
    Synthetic(&'a Arc<Row>, &'a Credit),
}

struct MatchedArtist<'a> {
    item: ArtistRef<'a>,
    relevance: Match,
    date: Option<&'a str>,
    id: &'a str,
    title_lower: Cow<'a, str>,
}

pub(super) fn artist_releases<'a>(
    catalog: &'a Catalog,
    artist_id: &str,
) -> HashMap<&'a str, ReleaseView<'a>> {
    let mut releases = catalog
        .releases()
        .into_iter()
        .filter(|(_, view)| view.row.credits.iter().any(|c| c.id == artist_id))
        .collect::<HashMap<_, _>>();
    let key = Id {
        kind: Kind::Artist,
        id: artist_id.to_owned(),
    };
    if let Some(detail) = catalog.details.get(&key) {
        for (id, album) in &detail.pages.rows {
            releases.insert(
                id.as_str(),
                ReleaseView {
                    row: &album.row,
                    tokens: &album.tokens,
                },
            );
        }
    }
    releases
}

pub(super) fn has_at_least_artists(catalog: &Catalog, needed: usize) -> bool {
    let mut count = 0;
    let mut seen = HashSet::new();
    for artist in catalog.groups[&Kind::Artist].rows.values() {
        if !genre_matches(&catalog.genres, None) {
            break;
        }
        if artist_match_tokens(
            &catalog.words,
            &artist.tokens,
            artist.parent_tokens.as_deref(),
            &[],
        )
        .is_some()
        {
            count += 1;
            if count >= needed {
                return true;
            }
        }
        seen.insert(artist.row.key.id.as_str());
    }
    for album in catalog.releases().into_values() {
        let Some(relevance) = catalog.release_matches(album) else {
            continue;
        };
        for (idx, credit) in album.row.credits.iter().enumerate() {
            if seen.insert(credit.id.as_str())
                && synthetic_artist_match(&catalog.words, album.tokens, idx, &[relevance]).is_some()
            {
                count += 1;
                if count >= needed {
                    return true;
                }
            }
        }
    }
    false
}

type SyntheticMap<'a> = HashMap<&'a str, (ReleaseView<'a>, usize, &'a Credit)>;
type RelatedMap<'a> = HashMap<&'a str, RelatedRelease<'a>>;

fn collect_artist_candidates<'a>(catalog: &'a Catalog) -> (SyntheticMap<'a>, RelatedMap<'a>) {
    let mut synthetic = HashMap::<&str, (ReleaseView<'_>, usize, &Credit)>::new();
    let mut related = HashMap::<&str, RelatedRelease<'_>>::new();
    for album in catalog.releases().into_values() {
        let Some(relevance) = catalog.release_matches(album) else {
            continue;
        };
        for (idx, credit) in album.row.credits.iter().enumerate() {
            if !catalog.groups[&Kind::Artist].rows.contains_key(&credit.id) {
                synthetic
                    .entry(credit.id.as_str())
                    .or_insert((album, idx, credit));
            }
            let date = album.row.date.as_deref();
            related
                .entry(credit.id.as_str())
                .and_modify(|entry| {
                    entry.max_match = entry.max_match.max(relevance);
                    if date > entry.max_date {
                        entry.max_date = date;
                    }
                })
                .or_insert(RelatedRelease {
                    max_match: relevance,
                    max_date: date,
                });
        }
    }
    (synthetic, related)
}

pub(super) fn artist_rows(catalog: &Catalog, scores: &Scores) -> Vec<Row> {
    let (synthetic, related) = collect_artist_candidates(catalog);
    let allow_empty = genre_matches(&catalog.genres, None);
    let mut matched = Vec::new();
    for artist in catalog.groups[&Kind::Artist].rows.values() {
        let rel = related.get(artist.row.key.id.as_str()).copied();
        if !allow_empty && rel.is_none() {
            continue;
        }
        let max_slice = rel.map(|r| [r.max_match]);
        let rel_slice = max_slice.as_ref().map_or(&[][..], |s| &s[..]);
        let Some(relevance) = artist_match_tokens(
            &catalog.words,
            &artist.tokens,
            artist.parent_tokens.as_deref(),
            rel_slice,
        ) else {
            continue;
        };
        matched.push(MatchedArtist {
            item: ArtistRef::Direct(&artist.row),
            relevance,
            date: rel.and_then(|r| r.max_date),
            id: &artist.row.key.id,
            title_lower: Cow::Borrowed(&artist.tokens.title_lower),
        });
    }
    for (id, (album, idx, credit)) in synthetic {
        let rel = related.get(id).copied();
        if !allow_empty && rel.is_none() {
            continue;
        }
        let max_slice = rel.map(|r| [r.max_match]);
        let rel_slice = max_slice.as_ref().map_or(&[][..], |s| &s[..]);
        let Some(relevance) = synthetic_artist_match(&catalog.words, album.tokens, idx, rel_slice)
        else {
            continue;
        };
        matched.push(MatchedArtist {
            item: ArtistRef::Synthetic(album.row, credit),
            relevance,
            date: rel.and_then(|r| r.max_date),
            id: &credit.id,
            title_lower: fold_title_cow(&credit.name),
        });
    }
    sort_and_build_artists(&matched, catalog.sort, scores)
}

fn sort_and_build_artists(matched: &[MatchedArtist<'_>], sort: Sort, scores: &Scores) -> Vec<Row> {
    let mut keyed: Vec<_> = matched
        .iter()
        .enumerate()
        .map(|(idx, entry)| SortKey {
            payload: idx,
            title_lower: entry.title_lower.as_ref(),
            date: entry.date,
            relevance: entry.relevance,
            activity: scores.get(entry.id).copied().unwrap_or_default(),
            id: entry.id,
        })
        .collect();
    order_keys(&mut keyed, sort);
    keyed
        .into_iter()
        .map(|entry| {
            let item = &matched[entry.payload];
            let mut row = match item.item {
                ArtistRef::Direct(artist) => artist.clone(),
                ArtistRef::Synthetic(album, credit) => {
                    let mut artist = (**album).clone();
                    artist.key = Id {
                        kind: Kind::Artist,
                        id: credit.id.clone(),
                    };
                    artist.title.clone_from(&credit.name);
                    artist
                }
            };
            row.credits.clear();
            row.byline = None;
            row.edition = None;
            row.genre_id = None;
            row.hires = None;
            row.explicit = None;
            row.streamable = None;
            row.bit_depth = None;
            row.sample_rate = None;
            row.track_count = None;
            row.artwork = match item.item {
                ArtistRef::Direct(artist) => artist.artwork.clone(),
                ArtistRef::Synthetic(_, _) => None,
            };
            row.date = item.date.map(str::to_owned);
            row
        })
        .collect()
}
