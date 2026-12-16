use crate::qobuz::search::Row;
use std::borrow::Cow;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use unicode_segmentation::UnicodeSegmentation;

fn is_latin(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(
            ch as u32,
            0x00C0..=0x00D6
                | 0x00D8..=0x00F6
                | 0x00F8..=0x024F
                | 0x0250..=0x02AF
                | 0x1D00..=0x1DBF
                | 0x1E00..=0x1EFF
                | 0x2C60..=0x2C7F
                | 0xA720..=0xA7FF
                | 0xAB30..=0xAB6F
        )
}

fn push_non_ascii_words(
    value: &str,
    buf: &mut String,
    spans: &mut Vec<(u32, u32)>,
    scratch: &mut String,
) {
    scratch.clear();
    scratch.reserve(value.len());
    let mut latin = false;
    for ch in value.nfkd().flat_map(char::to_lowercase) {
        if is_combining_mark(ch) {
            if !latin && !scratch.ends_with(' ') && !scratch.is_empty() {
                scratch.push(ch);
            }
        } else if ch.is_alphanumeric() {
            latin = is_latin(ch);
            scratch.push(ch);
        } else {
            scratch.push(' ');
            latin = false;
        }
    }
    let mut word_start: Option<usize> = None;
    for ch in scratch.nfc() {
        if ch.is_whitespace() {
            if let Some(start) = word_start.take() {
                spans.push((start as u32, buf.len() as u32));
            }
        } else {
            if word_start.is_none() {
                word_start = Some(buf.len());
            }
            buf.push(ch);
        }
    }
    if let Some(start) = word_start {
        spans.push((start as u32, buf.len() as u32));
    }
}

fn tokenize_into(value: &str, buf: &mut String, spans: &mut Vec<(u32, u32)>, scratch: &mut String) {
    if !value.is_ascii() {
        push_non_ascii_words(value, buf, spans, scratch);
        return;
    }
    let bytes = value.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && !bytes[pos].is_ascii_alphanumeric() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let start = buf.len() as u32;
        while pos < bytes.len() && bytes[pos].is_ascii_alphanumeric() {
            buf.push(bytes[pos].to_ascii_lowercase() as char);
            pos += 1;
        }
        spans.push((start, buf.len() as u32));
    }
}

pub fn words(value: &str) -> Vec<String> {
    let mut buf = String::with_capacity(value.len());
    let mut spans = Vec::new();
    let mut scratch = String::new();
    tokenize_into(value, &mut buf, &mut spans, &mut scratch);
    spans
        .into_iter()
        .map(|(start, end)| buf[start as usize..end as usize].to_owned())
        .collect()
}

pub(super) fn fold_title_cow(value: &str) -> Cow<'_, str> {
    if value.is_ascii() {
        if value.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(value.to_ascii_lowercase())
        } else {
            Cow::Borrowed(value)
        }
    } else {
        Cow::Owned(value.to_lowercase())
    }
}

#[derive(Clone)]
pub(super) struct RowTokens {
    buf: Box<str>,
    word_spans: Box<[(u32, u32)]>,
    field_ends: Box<[u32]>,
    credits_end_field: usize,
    pub(super) title_lower: Box<str>,
}

impl RowTokens {
    pub(super) fn new(row: &Row) -> Self {
        let field_cap = 1 + row.credits.len() + usize::from(row.edition.is_some());
        let mut buf = String::with_capacity(row.title.len() + 24);
        let mut spans = Vec::with_capacity(8);
        let mut field_ends = Vec::with_capacity(field_cap);
        let mut scratch = String::new();

        tokenize_into(&row.title, &mut buf, &mut spans, &mut scratch);
        field_ends.push(spans.len() as u32);
        for credit in &row.credits {
            tokenize_into(&credit.name, &mut buf, &mut spans, &mut scratch);
            field_ends.push(spans.len() as u32);
        }
        let credits_end_field = field_ends.len();
        if let Some(edition) = row.edition.as_deref() {
            tokenize_into(edition, &mut buf, &mut spans, &mut scratch);
            field_ends.push(spans.len() as u32);
        }
        let title_lower = fold_title_cow(&row.title).into_owned().into_boxed_str();
        Self {
            buf: buf.into_boxed_str(),
            word_spans: spans.into_boxed_slice(),
            field_ends: field_ends.into_boxed_slice(),
            credits_end_field,
            title_lower,
        }
    }

    fn word(&self, span: (u32, u32)) -> &str {
        &self.buf[span.0 as usize..span.1 as usize]
    }

    fn field_spans(&self, index: usize) -> &[(u32, u32)] {
        let start = if index == 0 {
            0
        } else {
            self.field_ends[index - 1] as usize
        };
        let end = self.field_ends[index] as usize;
        &self.word_spans[start..end]
    }

    fn credit_spans(&self) -> &[(u32, u32)] {
        let start = self.field_ends[0] as usize;
        let end = self.field_ends[self.credits_end_field - 1] as usize;
        &self.word_spans[start..end]
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Match {
    direct: bool,
    tier: u8,
    credit: bool,
}

fn in_word(term: &str, word: &str) -> bool {
    if term.is_ascii() && word.is_ascii() {
        return word == term || (term.len() >= 3 && word.as_bytes().starts_with(term.as_bytes()));
    }
    word == term
        || (word.starts_with(term)
            && term.graphemes(true).nth(2).is_some()
            && word
                .graphemes(true)
                .zip(term.graphemes(true))
                .all(|(a, b)| a == b))
}

fn any_span_matches(tokens: &RowTokens, spans: &[(u32, u32)], pred: impl Fn(&str) -> bool) -> bool {
    spans.iter().any(|&span| pred(tokens.word(span)))
}

fn slice_equals_query(tokens: &RowTokens, spans: &[(u32, u32)], query: &[String]) -> bool {
    spans.len() == query.len()
        && spans
            .iter()
            .zip(query)
            .all(|(&span, q)| tokens.word(span) == q.as_str())
}

fn slice_window_eq(tokens: &RowTokens, spans: &[(u32, u32)], query: &[String]) -> bool {
    spans
        .windows(query.len())
        .any(|window| slice_equals_query(tokens, window, query))
}

fn any_field_window_eq(tokens: &RowTokens, query: &[String]) -> bool {
    (0..tokens.field_ends.len()).any(|idx| slice_window_eq(tokens, tokens.field_spans(idx), query))
}

fn score_tokens(
    query: &[String],
    own: &RowTokens,
    parent: Option<&RowTokens>,
    direct: bool,
) -> Option<Match> {
    if query.is_empty()
        || !query.iter().all(|term| {
            any_span_matches(own, &own.word_spans, |w| in_word(term, w))
                || parent.is_some_and(|p| any_span_matches(p, &p.word_spans, |w| in_word(term, w)))
        })
    {
        return None;
    }
    let tier = if slice_equals_query(own, own.field_spans(0), query) {
        4
    } else if any_field_window_eq(own, query)
        || parent.is_some_and(|p| any_field_window_eq(p, query))
    {
        3
    } else if query.iter().all(|term| {
        any_span_matches(own, &own.word_spans, |w| w == term.as_str())
            || parent.is_some_and(|p| any_span_matches(p, &p.word_spans, |w| w == term.as_str()))
    }) {
        2
    } else {
        1
    };
    let credit = query.iter().any(|term| {
        any_span_matches(own, own.credit_spans(), |w| in_word(term, w))
            || parent.is_some_and(|p| any_span_matches(p, p.credit_spans(), |w| in_word(term, w)))
    });
    Some(Match {
        direct,
        tier,
        credit,
    })
}

pub(super) fn matching_tokens(
    query: &[String],
    own: &RowTokens,
    parent: Option<&RowTokens>,
) -> Option<Match> {
    if let Some(direct) = score_tokens(query, own, None, true) {
        return Some(direct);
    }
    score_tokens(query, own, Some(parent?), false)
}

pub(super) fn artist_match_tokens(
    query: &[String],
    own: &RowTokens,
    parent: Option<&RowTokens>,
    releases: &[Match],
) -> Option<Match> {
    matching_tokens(query, own, parent).or_else(|| {
        releases.iter().copied().max().map(|mut value| {
            value.direct = false;
            value
        })
    })
}

pub(super) fn synthetic_artist_match(
    query: &[String],
    album_tokens: &RowTokens,
    credit_idx: usize,
    releases: &[Match],
) -> Option<Match> {
    let spans = album_tokens.field_spans(1 + credit_idx);
    let direct = (!query.is_empty()
        && query
            .iter()
            .all(|term| any_span_matches(album_tokens, spans, |w| in_word(term, w))))
    .then(|| {
        let tier = if slice_equals_query(album_tokens, spans, query) {
            4
        } else if slice_window_eq(album_tokens, spans, query) {
            3
        } else if query
            .iter()
            .all(|term| any_span_matches(album_tokens, spans, |w| w == term.as_str()))
        {
            2
        } else {
            1
        };
        Match {
            direct: true,
            tier,
            credit: false,
        }
    });
    direct.or_else(|| {
        releases.iter().copied().max().map(|mut value| {
            value.direct = false;
            value
        })
    })
}

#[cfg(test)]
pub(super) fn matching(query: &[String], row: &Row) -> Option<Match> {
    let own = RowTokens::new(row);
    let parent = row.parent.as_deref().map(RowTokens::new);
    matching_tokens(query, &own, parent.as_ref())
}
