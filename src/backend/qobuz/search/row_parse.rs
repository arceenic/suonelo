use super::{
    super::{
        f64_value, nonempty,
        resources::{identity, thumbnail_source},
        text::clean_catalog_text,
        u32_value,
    },
    Credit, Id, Kind, Row,
};
use serde_json::Value;
use std::sync::Arc;

fn display(value: &Value) -> Option<String> {
    nonempty(value).and_then(clean_catalog_text)
}

fn credit(value: &Value) -> Option<Credit> {
    let id = identity(&value["id"])?;
    if !(Id {
        kind: Kind::Artist,
        id: id.clone(),
    })
    .valid()
    {
        return None;
    }
    Some(Credit {
        id,
        name: display(&value["name"])?,
    })
}

fn main_credit(value: &Value) -> bool {
    let roles = &value["roles"];
    let is_main = |role: &Value| {
        role.as_str().is_some_and(|name| {
            name.eq_ignore_ascii_case("main-artist") || name.eq_ignore_ascii_case("main artist")
        })
    };
    is_main(roles)
        || roles
            .as_array()
            .is_some_and(|roles| roles.iter().any(is_main))
}

fn collect_credits(value: &Value, primary: &Value) -> (Option<String>, Vec<Credit>) {
    let primary_credit = credit(primary);
    let mut credits: Vec<_> = primary_credit.iter().cloned().collect();
    for item in value["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| main_credit(item))
    {
        if let Some(person) = credit(item)
            && !credits.iter().any(|current| current.id == person.id)
        {
            credits.push(person);
        }
    }
    (primary_credit.map(|c| c.id), credits)
}

fn parse_release_date(value: &Value) -> Option<String> {
    display(&value["release_date_original"]).filter(|text| {
        let bytes = text.as_bytes();
        bytes.len() == 10
            && bytes.iter().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
    })
}

pub fn row(kind: Kind, value: &Value, parent: Option<Arc<Row>>) -> Option<Row> {
    if parent.is_none() && value["displayable"].as_bool() == Some(false) {
        return None;
    }
    let key = Id {
        kind,
        id: identity(&value["id"])?,
    };
    if !key.valid() {
        return None;
    }
    let primary = &value[match kind {
        Kind::Album => "artist",
        Kind::Track => "performer",
        Kind::Artist => "name",
    }];
    let (primary_credit, credits) = collect_credits(value, primary);
    let parent = if kind == Kind::Track {
        parent.or_else(|| row(Kind::Album, &value["album"], None).map(Arc::new))
    } else {
        None
    };
    let release = parent.as_ref().map(|row| row.key.id.clone()).or_else(|| {
        (kind == Kind::Track)
            .then(|| identity(&value["album"]["id"]))
            .flatten()
    });
    let title_field = if kind == Kind::Artist {
        "name"
    } else {
        "title"
    };
    Some(Row {
        key,
        title: display(&value[title_field])?,
        byline: display(&primary["name"]),
        credits,
        edition: display(&value["version"]),
        date: parse_release_date(value),
        genre_id: u32_value(&value["genre"]["id"]),
        bit_depth: u32_value(&value["maximum_bit_depth"]),
        sample_rate: f64_value(&value["maximum_sampling_rate"])
            .filter(|rate| rate.is_finite() && *rate > 0.0),
        hires: value["hires"].as_bool(),
        explicit: value["parental_warning"].as_bool(),
        streamable: value["streamable"].as_bool(),
        track_count: u32_value(&value["tracks_count"]),
        disc: u32_value(&value["media_number"]),
        number: u32_value(&value["track_number"]),
        duration: u32_value(&value["duration"]),
        artwork: thumbnail_source(value)
            .and_then(|source| crate::net_url::sanitize_qobuz_artwork_url(&source))
            .or_else(|| parent.as_ref()?.artwork.clone()),
        primary_credit,
        parent,
        release,
    })
}
