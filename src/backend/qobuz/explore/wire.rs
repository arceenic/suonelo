use super::super::{
    search::{Kind, Row, dto::CatalogPageWire},
    serde_helpers::{FlexText, FlexU32, skip_seq},
    text::clean_catalog_text,
};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::{fmt, sync::Arc};

#[derive(Debug, Default, Deserialize)]
pub(super) struct GenreWire {
    #[serde(default)]
    pub id: FlexU32,
    #[serde(default)]
    pub name: FlexText,
}

#[derive(Debug, Default, Deserialize)]
struct AwardInnerWire {
    #[serde(default)]
    name: FlexText,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AwardWire(pub Option<String>);

impl<'de> de::Deserialize<'de> for AwardWire {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = AwardWire;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an award entry")
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                Ok(AwardWire(clean_catalog_text(s)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name: Option<String> = None;
                let mut award: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => name = map.next_value::<FlexText>()?.0,
                        "award" => {
                            award = map
                                .next_value::<Option<AwardInnerWire>>()?
                                .and_then(|a| a.name.0);
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(AwardWire(name.or(award)))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(AwardWire(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                skip_seq(seq)?;
                Ok(AwardWire(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) fn format_version_edition(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let stripped = raw
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .map(str::trim)
        .unwrap_or(raw);
    (!stripped.is_empty()).then(|| format!("({stripped})"))
}

pub(super) fn extract_detail_tracks(
    tracks_page: Option<CatalogPageWire>,
    item_track_count: Option<u32>,
    parent: Option<Arc<Row>>,
) -> (Option<usize>, usize, Vec<Row>) {
    let Some(page) = tracks_page else {
        return (item_track_count.map(|c| c as usize), 0, Vec::new());
    };
    let total = page
        .total
        .0
        .or_else(|| item_track_count.map(|c| c as usize));
    let items = page.items.map(|v| v.0).unwrap_or_default();
    let raw_count = items.len();
    let tracks = items
        .into_iter()
        .filter_map(|item| item.into_row(Kind::Track, parent.clone(), true))
        .collect();
    (total, raw_count, tracks)
}
