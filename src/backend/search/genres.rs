use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Taxonomy {
    storefront_coverage_verified: bool,
    storefront_nodes: usize,
    genres: Vec<Genre>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Genre {
    pub id: u32,
    pub(super) label: String,
    pub(super) parent: Option<u32>,
    pub(super) path: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) storefront_path: Vec<u32>,
}

static GENRES: LazyLock<Vec<Genre>> = LazyLock::new(|| {
    let asset = serde_json::from_str::<Taxonomy>(include_str!("genres.json"))
        .expect("bundled genre taxonomy");
    assert!(asset.storefront_coverage_verified && asset.storefront_nodes == asset.genres.len());
    asset.genres
});

static GENRE_MAP: LazyLock<HashMap<u32, &'static Genre>> =
    LazyLock::new(|| GENRES.iter().map(|genre| (genre.id, genre)).collect());

pub fn genres() -> &'static [Genre] {
    &GENRES
}

pub(super) fn is_valid_genre(id: u32) -> bool {
    GENRE_MAP.contains_key(&id)
}

pub(super) fn genre_matches(selected: &HashSet<u32>, id: Option<u32>) -> bool {
    selected.is_empty()
        || selected.len() == GENRES.len()
        || id.is_some_and(|id| {
            GENRE_MAP.get(&id).is_some_and(|genre| {
                genre
                    .path
                    .iter()
                    .chain(&genre.storefront_path)
                    .any(|ancestor| selected.contains(ancestor))
            })
        })
}
