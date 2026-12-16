mod scalars;

pub(super) use scalars::{FlexBool, FlexF64, FlexId, FlexU32, FlexUsize};

use super::text::{clean_catalog_text, normalize_api_str};
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;
use url::Url;

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn u32_value(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn f64_value(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
}

pub(super) fn nonempty(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub(super) fn media_url(value: &Value) -> Option<Url> {
    nonempty(value).and_then(crate::net_url::parse_https_url)
}

pub(super) fn parse_positive_id(value: &Value) -> Option<String> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
}

pub(super) fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

pub(super) fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! ignore_non_matching_visits {
    ($default:expr, $($skip:ident),* $(,)?) => {
        $(ignore_visit_one!($default, $skip);)*
    };
}

macro_rules! ignore_visit_one {
    ($default:expr, none) => {
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    ($default:expr, bool) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    ($default:expr, int) => {
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    ($default:expr, f64) => {
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    ($default:expr, str) => {
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    ($default:expr, seq) => {
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            skip_seq(seq)?;
            Ok($default)
        }
    };
    ($default:expr, map) => {
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            skip_map(map)?;
            Ok($default)
        }
    };
}

pub(super) use ignore_non_matching_visits;
pub(super) use ignore_visit_one;

macro_rules! flex_str_wrapper {
    ($name:ident, $expecting:expr, $parse:expr) => {
        #[derive(Clone, Debug, Default)]
        pub(super) struct $name(pub Option<String>);

        impl<'de> de::Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }
                    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                        Ok($name(($parse)(s)))
                    }
                    ignore_non_matching_visits!($name(None), none, bool, int, f64, seq, map);
                }
                deserializer.deserialize_any(V)
            }
        }
    };
}

flex_str_wrapper!(FlexText, "an optional text field", clean_catalog_text);
flex_str_wrapper!(FlexApiText, "an optional normalized string", |s: &str| {
    let normalized = normalize_api_str(s);
    let trimmed = normalized.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
});
flex_str_wrapper!(FlexRawText, "an optional raw string", |s: &str| {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
});

#[derive(Clone, Debug, Default)]
pub(super) struct FlexImage {
    pub small: Option<String>,
    pub thumbnail: Option<String>,
    pub medium: Option<String>,
    pub large: Option<String>,
    pub direct: Option<String>,
}

impl FlexImage {
    pub(super) fn find_small_first<R>(&self, f: impl FnMut(&str) -> Option<R>) -> Option<R> {
        [
            self.small.as_deref(),
            self.thumbnail.as_deref(),
            self.medium.as_deref(),
            self.large.as_deref(),
            self.direct.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find_map(f)
    }

    pub(super) fn find_large_first<R>(&self, f: impl FnMut(&str) -> Option<R>) -> Option<R> {
        [
            self.large.as_deref(),
            self.medium.as_deref(),
            self.small.as_deref(),
            self.thumbnail.as_deref(),
            self.direct.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find_map(f)
    }
}

impl<'de> de::Deserialize<'de> for FlexImage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FlexImage;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an image map or URL string")
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                let t = s.trim();
                Ok(FlexImage {
                    direct: (!t.is_empty()).then(|| t.to_owned()),
                    ..Default::default()
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut img = FlexImage::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "small" => img.small = map.next_value::<FlexRawText>()?.0,
                        "thumbnail" => img.thumbnail = map.next_value::<FlexRawText>()?.0,
                        "medium" => img.medium = map.next_value::<FlexRawText>()?.0,
                        "large" => img.large = map.next_value::<FlexRawText>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(img)
            }
            ignore_non_matching_visits!(FlexImage::default(), none, bool, int, f64, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct StringOrVec(pub Vec<String>);

impl<'de> de::Deserialize<'de> for StringOrVec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StringOrVec;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or array of strings")
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                Ok(StringOrVec(vec![s.to_owned()]))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<FlexRawText>()? {
                    if let Some(s) = item.0 {
                        out.push(s);
                    }
                }
                Ok(StringOrVec(out))
            }
            ignore_non_matching_visits!(StringOrVec(Vec::new()), none, bool, int, f64, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Clone, Debug)]
pub(super) struct FlexVec<T>(pub Vec<T>);

impl<T> Default for FlexVec<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, T: de::Deserialize<'de>> de::Deserialize<'de> for FlexVec<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: de::Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = FlexVec<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional sequence")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(256));
                while let Some(item) = seq.next_element::<T>()? {
                    out.push(item);
                }
                Ok(FlexVec(out))
            }
            ignore_non_matching_visits!(FlexVec(Vec::new()), none, bool, int, f64, str, map);
        }
        deserializer.deserialize_any(V(std::marker::PhantomData))
    }
}
