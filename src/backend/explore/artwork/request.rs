use std::{sync::Arc, time::Instant};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{ArtworkService, ExploreArtwork, Flight, Target, serving};
use crate::{
    app::App,
    error::Result,
    explore::{
        artwork_store::{self, Publication, StoredSet},
        stale,
    },
    qobuz::explore::ExploreItemKind,
};

pub async fn artwork(
    app: &Arc<App>,
    kind: ExploreItemKind,
    id: String,
    detail: bool,
) -> Result<Option<ExploreArtwork>> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let (target, epoch, session, account, account_cancel, _request) = {
        let state = app.state();
        state.ensure_open()?;
        let Some(account) = state.fingerprint.clone() else {
            return Ok(None);
        };
        let target = state
            .explore
            .artwork_url(kind, &id, detail)
            .and_then(|url| {
                let shared_hires =
                    state.explore.artwork_url(kind, &id, true).as_deref() == Some(url.as_str());
                Target::new(&url, kind, detail || shared_hires)
            });
        (
            target,
            state.account_epoch,
            state.explore.artwork_session(),
            account,
            state.account_cancel.clone(),
            app.tasks.token(),
        )
    };
    let Some(target) = target else {
        return Ok(None);
    };
    let source = target.source();
    let permit = tokio::select! {biased;
        _ = admission.cancel.cancelled() => return Err(stale()),
        _ = account_cancel.cancelled() => return Err(stale()),
        _ = app.stop.cancelled() => return Err(stale()),
        permit = app.explore_artwork.io.clone().acquire_owned() => permit.ok().ok_or_else(stale)?,
    };
    if admission.cancel.is_cancelled() || account_cancel.is_cancelled() || app.stop.is_cancelled() {
        return Err(stale());
    }
    let storage = app.storage.clone();
    let a = account.clone();
    let s = source.clone();
    let item_key = super::key(kind, &id);
    let _ = app
        .tasks
        .spawn_blocking(move || {
            let _permit = permit;
            storage.with_db(|db| {
                artwork_store::record_membership(
                    db,
                    &a,
                    &item_key,
                    if detail { "detail" } else { "card" },
                    &s,
                )
                .map_err(crate::error::AppError::database)
            })
        })
        .await;
    let set = ensure(app, target, epoch, true).await?;
    let state = app.state();
    if admission.cancel.is_cancelled()
        || !app.lifecycle.current(admission.cycle)
        || state.account_epoch != epoch
        || state.explore.artwork_session() != session
        || state
            .explore
            .artwork_url(kind, &id, detail)
            .and_then(|url| Target::new(&url, kind, detail))
            .is_none_or(|target| target.source() != source)
    {
        return Err(stale());
    }
    Ok(set.map(|set| serving::descriptor(&session, epoch, &source, set)))
}

pub(super) async fn ensure(
    app: &Arc<App>,
    target: Target,
    epoch: u64,
    foreground: bool,
) -> Result<Option<StoredSet>> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let (account, account_cancel) = {
        let state = app.state();
        if state.closing || state.account_epoch != epoch {
            return Err(stale());
        }
        let Some(account) = state.fingerprint.clone() else {
            return Ok(None);
        };
        (account, state.account_cancel.clone())
    };
    let source = target.source();
    let (mut receiver, owner) = join(
        &app.explore_artwork,
        epoch,
        &source,
        foreground,
        target.hires,
        &admission.cancel,
    )?;
    if let Some(identity) = owner {
        let app = app.clone();
        let tracker = app.tasks.clone();
        let cancel = account_cancel.child_token();
        let linked = cancel.clone();
        let done = CancellationToken::new();
        let monitor_done = done.clone();
        let stop = app.stop.clone();
        let suspend = admission.cancel.clone();
        tracker.spawn(async move {
            tokio::select! { _ = monitor_done.cancelled() => return, _ = suspend.cancelled() => {}, _ = stop.cancelled() => {} }
            linked.cancel();
        });
        let work_admission = admission.clone();
        tracker.spawn(async move {
            let result = Work {
                app: &app,
                target: &target,
                account: &account,
                epoch,
                identity,
                admission: &work_admission,
                cancel: &cancel,
            }
            .run()
            .await;
            done.cancel();
            let mut flights = app.explore_artwork.flights.lock().unwrap();
            let key = (epoch, source);
            if flights
                .get(&key)
                .is_some_and(|flight| flight.identity == identity)
                && let Some(flight) = flights.remove(&key)
            {
                let _ = flight.sender.send(Some(result));
            }
        });
    }
    loop {
        if admission.cancel.is_cancelled()
            || account_cancel.is_cancelled()
            || app.stop.is_cancelled()
            || !app.lifecycle.current(admission.cycle)
        {
            return Err(stale());
        }
        if let Some(result) = receiver.borrow().clone() {
            return Ok(result);
        }
        tokio::select! {
            biased;
            _ = admission.cancel.cancelled() => return Err(stale()),
            _ = account_cancel.cancelled() => return Err(stale()),
            _ = app.stop.cancelled() => return Err(stale()),
            changed = receiver.changed() => if changed.is_err() { return Ok(None); },
        }
    }
}

fn join(
    service: &ArtworkService,
    epoch: u64,
    source: &str,
    foreground: bool,
    hires: bool,
    admission_cancel: &CancellationToken,
) -> Result<(watch::Receiver<super::SharedResult>, Option<i64>)> {
    let mut flights = service.flights.lock().unwrap();
    let key = (epoch, source.to_owned());
    if flights
        .get(&key)
        .is_some_and(|flight| flight.admission_cancel.is_cancelled())
    {
        flights.remove(&key);
    }
    if let Some(flight) = flights.get_mut(&key) {
        let promoted = foreground && !flight.foreground;
        flight.foreground |= foreground;
        flight.hires |= hires;
        if foreground {
            service.cpu.promote(flight.identity);
        }
        if promoted {
            service.priority_changed.notify_waiters();
        }
        return Ok((flight.sender.subscribe(), None));
    }
    if flights.len() >= 64 {
        return Err(stale());
    }
    let identity = service.identity();
    let (sender, receiver) = watch::channel(None);
    flights.insert(
        key,
        Flight {
            identity,
            foreground,
            hires,
            admission_cancel: admission_cancel.clone(),
            sender,
        },
    );
    Ok((receiver, Some(identity)))
}

fn stored_from_variant_set(set: &crate::media::explore_artwork::VariantSet) -> StoredSet {
    StoredSet {
        revision: set.revision.clone(),
        variants: set
            .variants
            .iter()
            .map(|variant| artwork_store::StoredVariant {
                width: variant.width,
                height: variant.height,
                encoded_bytes: variant.jpeg.len(),
            })
            .collect(),
    }
}

struct Work<'a> {
    app: &'a Arc<App>,
    target: &'a Target,
    account: &'a str,
    epoch: u64,
    identity: i64,
    admission: &'a crate::lifecycle::Admission,
    cancel: &'a CancellationToken,
}

impl Work<'_> {
    fn valid(&self) -> bool {
        !self.cancel.is_cancelled()
            && !self.admission.cancel.is_cancelled()
            && !self.app.stop.is_cancelled()
            && self.app.lifecycle.current(self.admission.cycle)
    }

    async fn cached(&self) -> Option<StoredSet> {
        let storage = self.app.storage.clone();
        let account = self.account.to_owned();
        let source = self.target.source();
        let foreground = self.requirements().1;
        let app = self.app.clone();
        let cancel = self.cancel.clone();
        let admission = self.admission.clone();
        tokio::task::spawn_blocking(move || {
            let cached = artwork_store::load(&storage, &account, &source);
            if foreground
                && cached.is_some()
                && !artwork_store::lease(&storage, &account, &source, || {
                    !cancel.is_cancelled()
                        && !admission.cancel.is_cancelled()
                        && !app.stop.is_cancelled()
                        && app.lifecycle.current(admission.cycle)
                })
                .ok()?
            {
                return None;
            }
            cached
        })
        .await
        .ok()
        .flatten()
    }

    async fn run(&self) -> Option<StoredSet> {
        let _background_owner = self
            .background_slot(&self.app.explore_artwork.background_owners)
            .await?;
        // A retired/cancelled flight keeps this slot until every blocking DB/CPU task
        // it owns has actually exited. New sleep cycles cannot grow physical owners.
        let _owner = tokio::select! {biased;
            _ = self.cancel.cancelled() => return None,
            _ = self.admission.cancel.cancelled() => return None,
            _ = self.app.stop.cancelled() => return None,
            permit = self.app.explore_artwork.owners.acquire() => permit.ok()?,
        };
        let cached = self.cached().await;
        if !self.valid() {
            return None;
        }
        if cached.is_some() {
            return cached;
        }
        let storage = self.app.storage.clone();
        let ticket = tokio::task::spawn_blocking(move || artwork_store::next_ticket(&storage))
            .await
            .ok()?
            .ok()?;
        if !self.valid() {
            return None;
        }
        let _background_source = self
            .background_slot(&self.app.explore_artwork.background_sources)
            .await?;
        // Retain network admission through CPU exit, bounding live compressed sources to four.
        let _network = tokio::select! { biased; _ = self.cancel.cancelled() => return None,
        permit=self.app.explore_artwork.network.acquire() => permit.ok()? };
        if let Some(reusable) = self.reusable().await {
            let stored = stored_from_variant_set(&reusable);
            if !self.valid() || !self.commit(reusable, Vec::new(), ticket).await || !self.valid() {
                return None;
            }
            return Some(stored);
        }
        if !self.valid() {
            return None;
        }
        let (set, legacy_hashes) = self.transformed().await?;
        let stored = stored_from_variant_set(&set);
        if !self.valid() || !self.commit(set, legacy_hashes, ticket).await {
            return None;
        }
        if !self.valid() {
            return None;
        }
        Some(stored)
    }

    fn requirements(&self) -> (bool, bool) {
        self.app
            .explore_artwork
            .flights
            .lock()
            .unwrap()
            .get(&(self.epoch, self.target.source()))
            .map_or((self.target.hires, false), |flight| {
                (flight.hires, flight.foreground)
            })
    }

    /// Background work leaves one owner/source slot available to foreground work.
    /// Promoting a joined flight wakes the same pending admission without a new job.
    async fn background_slot<'a>(
        &'a self,
        pool: &'a tokio::sync::Semaphore,
    ) -> Option<Option<tokio::sync::SemaphorePermit<'a>>> {
        loop {
            let changed = self.app.explore_artwork.priority_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.requirements().1 {
                return Some(None);
            }
            tokio::select! {biased;
                _=self.cancel.cancelled()=>return None,
                _=self.admission.cancel.cancelled()=>return None,
                _=self.app.stop.cancelled()=>return None,
                _=&mut changed=>continue,
                permit=pool.acquire()=>return Some(Some(permit.ok()?)),
            }
        }
    }

    async fn reusable(&self) -> Option<crate::media::explore_artwork::VariantSet> {
        let storage = self.app.storage.clone();
        let account = self.account.to_owned();
        let source = self.target.source();
        tokio::task::spawn_blocking(move || artwork_store::reusable(&storage, &account, &source))
            .await
            .ok()
            .flatten()
    }

    async fn encode(
        &self,
        target: &Target,
        bytes: Vec<u8>,
        foreground: bool,
    ) -> std::result::Result<crate::media::explore_artwork::VariantSet, crate::media::MediaError>
    {
        self.app
            .explore_artwork
            .cpu
            .transform(
                self.app,
                crate::explore::artwork_worker::TransformRequest {
                    bytes,
                    class: target.class(),
                    ladder: target.ladder,
                    cancel: self.cancel.clone(),
                    cycle: self.admission.cycle,
                    identity: self.identity,
                    foreground,
                },
            )
            .await
    }

    async fn transformed(
        &self,
    ) -> Option<(crate::media::explore_artwork::VariantSet, Vec<String>)> {
        let mut target = self.target.clone();
        target.hires |= self.requirements().0;
        let fetched = super::source::source_bytes(self.app, &target, self.cancel).await;
        let (bytes, legacy_hashes) = if let Some(fetched) = fetched {
            fetched
        } else {
            if target.hires || !self.requirements().0 {
                return None;
            }
            target.hires = true;
            super::source::source_bytes(self.app, &target, self.cancel).await?
        };
        // Both old thumbnail classes were accepted before adaptive sets; migrate the
        // freshest sufficient legacy bytes without imposing the smaller network class.
        target.hires |= !legacy_hashes.is_empty();
        let foreground = self.requirements().1;
        let transformed = self.encode(&target, bytes, foreground).await;
        let upgraded = self.requirements().0;
        let set = match transformed {
            Ok(set) => set,
            Err(_)
                if (!legacy_hashes.is_empty() || (!target.hires && upgraded)) && self.valid() =>
            {
                target.hires |= upgraded;
                let bytes = super::source::fetch_source(self.app, &target, self.cancel).await?;
                self.encode(&target, bytes, foreground).await.ok()?
            }
            Err(_) => return None,
        };
        Some((set, legacy_hashes))
    }

    async fn commit(
        &self,
        set: crate::media::explore_artwork::VariantSet,
        legacy_hashes: Vec<String>,
        ticket: i64,
    ) -> bool {
        let app = self.app.clone();
        let account = self.account.to_owned();
        let source = self.target.source();
        let cancel = self.cancel.clone();
        let suspended = self.admission.cancel.clone();
        let cycle = self.admission.cycle;
        let start = Instant::now();
        let foreground = self.requirements().1;
        let committed = tokio::task::spawn_blocking(move || {
            artwork_store::publish(
                &app.storage,
                Publication {
                    account: &account,
                    source: &source,
                    request_id: ticket,
                    set: &set,
                    legacy_hashes: &legacy_hashes,
                    foreground,
                },
                || {
                    !cancel.is_cancelled()
                        && !suspended.is_cancelled()
                        && !app.stop.is_cancelled()
                        && app.lifecycle.current(cycle)
                },
            )
            .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
        crate::diagnostics::preload::mark(
            "explore_artwork_commit",
            serde_json::json!({"cycle":cycle,"epoch":self.epoch,
            "operation":self.identity,"elapsedMs":start.elapsed().as_secs_f64()*1000.0,"committed":committed}),
        );
        self.app.explore_artwork.commit_micros.fetch_add(
            start.elapsed().as_micros() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        committed
    }
}

#[cfg(test)]
mod priority_tests;
