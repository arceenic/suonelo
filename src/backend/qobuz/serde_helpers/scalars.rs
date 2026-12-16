use super::{ignore_non_matching_visits, ignore_visit_one, skip_map, skip_seq, valid_id};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

#[derive(Clone, Debug, Default)]
pub(in crate::qobuz) struct FlexId(pub Option<String>);

impl<'de> de::Deserialize<'de> for FlexId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FlexId;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a catalog identifier")
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(FlexId((v > 0).then(|| v.to_string())))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(FlexId(
                    u64::try_from(v)
                        .ok()
                        .filter(|n| *n > 0)
                        .map(|n| n.to_string()),
                ))
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                let t = s.trim();
                Ok(FlexId(
                    (!t.is_empty() && t != "0" && valid_id(t)).then(|| t.to_owned()),
                ))
            }
            ignore_non_matching_visits!(FlexId(None), none, bool, f64, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

macro_rules! flex_int_wrapper {
    ($name:ident, $ty:ty, $expecting:expr, parse_str) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub(in crate::qobuz) struct $name(pub Option<$ty>);
        impl<'de> de::Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }
                    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                        Ok($name(<$ty>::try_from(v).ok()))
                    }
                    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                        Ok($name(<$ty>::try_from(v).ok()))
                    }
                    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                        Ok($name(s.parse().ok()))
                    }
                    ignore_non_matching_visits!($name(None), none, bool, f64, seq, map);
                }
                deserializer.deserialize_any(V)
            }
        }
    };
    ($name:ident, $ty:ty, $expecting:expr) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub(in crate::qobuz) struct $name(pub Option<$ty>);
        impl<'de> de::Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }
                    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                        Ok($name(<$ty>::try_from(v).ok()))
                    }
                    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                        Ok($name(<$ty>::try_from(v).ok()))
                    }
                    ignore_non_matching_visits!($name(None), none, bool, f64, str, seq, map);
                }
                deserializer.deserialize_any(V)
            }
        }
    };
}

flex_int_wrapper!(FlexU32, u32, "an optional u32", parse_str);
flex_int_wrapper!(FlexUsize, usize, "an optional usize");

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::qobuz) struct FlexF64(pub Option<f64>);

impl<'de> de::Deserialize<'de> for FlexF64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FlexF64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a positive finite f64")
            }
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(FlexF64((v.is_finite() && v > 0.0).then_some(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                self.visit_f64(v as f64)
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                self.visit_f64(v as f64)
            }
            fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
                Ok(FlexF64(
                    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0),
                ))
            }
            ignore_non_matching_visits!(FlexF64(None), none, bool, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::qobuz) struct FlexBool(pub Option<bool>);

impl<'de> de::Deserialize<'de> for FlexBool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FlexBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional bool")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(FlexBool(Some(v)))
            }
            ignore_non_matching_visits!(FlexBool(None), none, int, f64, str, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}
