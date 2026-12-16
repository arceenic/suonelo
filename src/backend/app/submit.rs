use super::{App, AppState};
use crate::{
    error::{AppError, Result},
    qobuz::{CanonicalResource, ResourceKey, normalize_link},
    queue,
    storage::{Bookmark, Settings},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    Downloads,
    Bookmarks,
}

#[derive(Serialize)]
pub struct RejectedLink {
    url: String,
    reason: String,
}

#[derive(Default, Serialize)]
pub struct SubmissionReport {
    pub(super) accepted: Vec<String>,
    pub(super) duplicates: Vec<String>,
    invalid: Vec<RejectedLink>,
}

impl App {
    pub fn submit(
        self: &Arc<Self>,
        text: String,
        destination: Destination,
    ) -> Result<SubmissionReport> {
        self.submit_with_options(text, destination, None, false)
    }

    pub fn submit_with_options(
        self: &Arc<Self>,
        text: String,
        destination: Destination,
        quality_override: Option<u8>,
        strict_file: bool,
    ) -> Result<SubmissionReport> {
        if quality_override.is_some_and(|tier| !(1..=4).contains(&tier)) {
            return Err(AppError::invalid(
                "links",
                "Choose a quality tier from 1 through 4.",
            ));
        }
        if text.len() > crate::link_import::MAX_LINK_BYTES {
            return Err(AppError::invalid(
                "links",
                "The pasted link list is too large.",
            ));
        }
        let preflight = strict_file
            .then(|| crate::link_import::validate_import_snapshot(&text))
            .transpose()?;
        let mut report = SubmissionReport::default();
        let mut state = self.state();
        state.ensure_ready()?;
        let effective_settings = effective_submission_settings(&state.settings, quality_override);
        let mut seen = initial_seen_keys(&state, destination);
        let links = if let Some(preflight) = preflight {
            collect_preflight_links(
                preflight.links,
                &state,
                destination,
                &effective_settings,
                &mut seen,
                &mut report,
            )
        } else {
            collect_freeform_links(
                &text,
                &state,
                destination,
                &effective_settings,
                &mut seen,
                &mut report,
            )
        };
        self.accept_links(&mut state, links, destination, quality_override)?;
        Ok(report)
    }

    fn accept_links(
        self: &Arc<Self>,
        state: &mut AppState,
        links: Vec<CanonicalResource>,
        destination: Destination,
        quality_override: Option<u8>,
    ) -> Result<()> {
        let reason = state.waiting_reason();
        match destination {
            Destination::Downloads => {
                let settings = state.settings.clone();
                let requests = links
                    .into_iter()
                    .map(queue::QueueEntryRequest::from_link)
                    .collect();
                state
                    .queue
                    .enqueue_requests(requests, &settings, reason, quality_override);
            }
            Destination::Bookmarks if !links.is_empty() => {
                let bookmarks = links
                    .into_iter()
                    .map(|link| {
                        let id = state.next_bookmark;
                        state.next_bookmark += 1;
                        Bookmark::new(id, link, reason.to_owned())
                    })
                    .collect::<Vec<_>>();
                self.storage.save_bookmarks(&bookmarks)?;
                for bookmark in bookmarks {
                    let id = bookmark.dto.id;
                    state
                        .bookmark_activity
                        .insert(id, crate::search::activity::event_time());
                    state.bookmarks.insert(id, bookmark);
                    self.resolve_bookmark(state, id);
                }
                state.bookmarks_changed();
            }
            _ => (),
        }
        Ok(())
    }
}

fn effective_submission_settings(settings: &Settings, quality_override: Option<u8>) -> Settings {
    let mut effective = settings.clone();
    if let Some(quality) = quality_override {
        effective.output.quality = quality;
    }
    effective
}

fn initial_seen_keys(state: &AppState, destination: Destination) -> HashSet<ResourceKey> {
    match destination {
        Destination::Downloads => HashSet::new(),
        Destination::Bookmarks => state
            .bookmarks
            .values()
            .map(|bookmark| bookmark.key.clone())
            .collect(),
    }
}

fn is_duplicate_link(
    key: &ResourceKey,
    state: &AppState,
    destination: Destination,
    effective_settings: &Settings,
    seen: &mut HashSet<ResourceKey>,
) -> bool {
    if !seen.insert(key.clone()) {
        return true;
    }
    matches!(destination, Destination::Downloads)
        && state
            .queue
            .is_duplicate_request(key, None, effective_settings)
}

fn collect_preflight_links(
    links: Vec<CanonicalResource>,
    state: &AppState,
    destination: Destination,
    effective_settings: &Settings,
    seen: &mut HashSet<ResourceKey>,
    report: &mut SubmissionReport,
) -> Vec<CanonicalResource> {
    links
        .into_iter()
        .filter_map(|link| {
            if !is_duplicate_link(&link.key, state, destination, effective_settings, seen) {
                report.accepted.push(link.original_url.clone());
                Some(link)
            } else {
                report.duplicates.push(link.original_url);
                None
            }
        })
        .collect()
}

fn collect_freeform_links(
    text: &str,
    state: &AppState,
    destination: Destination,
    effective_settings: &Settings,
    seen: &mut HashSet<ResourceKey>,
    report: &mut SubmissionReport,
) -> Vec<CanonicalResource> {
    text.split_whitespace()
        .filter_map(|raw| match normalize_link(raw) {
            Ok(link)
                if !is_duplicate_link(&link.key, state, destination, effective_settings, seen) =>
            {
                report.accepted.push(raw.to_owned());
                Some(link)
            }
            Ok(_) => {
                report.duplicates.push(raw.to_owned());
                None
            }
            Err(error) => {
                report.invalid.push(RejectedLink {
                    url: raw.to_owned(),
                    reason: error.message,
                });
                None
            }
        })
        .collect()
}
