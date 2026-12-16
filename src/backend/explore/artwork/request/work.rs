use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use tokio_util::sync::CancellationToken;

use super::super::Target;
use crate::{
    app::App,
    explore::artwork_store::{self, Publication, StoredSet, StoredVariant},
    media::explore_artwork::VariantSet,
};

pub(super) struct Work<'a> {
    pub app: &'a Arc<App>,
    pub target: &'a Target,
    pub account: &'a str,
    pub epoch: u64,
    pub identity: i64,
    pub foreground: &'a AtomicBool,
    pub hires: &'a AtomicBool,
    pub admission: &'a crate::lifecycle::Admission,
    pub cancel: &'a CancellationToken,
}

impl Work<'_> {
    fn valid(&self) -> bool {
        !self.cancel.is_cancelled()
            && !self.admission.cancel.is_cancelled()
            && !self.app.stop.is_cancelled()
            && self.app.lifecycle.current(self.admission.cycle)
    }

    fn is_foreground(&self) -> bool {
        self.foreground.load(Ordering::Acquire)
    }

    fn is_hires(&self) -> bool {
        self.hires.load(Ordering::Acquire)
    }

    async fn cached(&self) -> Option<StoredSet> {
        let storage = self.app.storage.clone();
        let account = self.account.to_owned();
        let source = self.target.source.clone();
        let foreground = self.is_foreground();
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

    pub(super) async fn run(&self) -> Option<StoredSet> {
        let _background_owner = self
            .background_slot(&self.app.explore_artwork.background_owners)
            .await?;
        // A retired/cancelled flight keeps this slot until every blocking DB/CPU task
        // it owns has actually exited. New sleep cycles cannot grow physical owners.
        let _owner = tokio::select! {
            biased;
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
        let _network = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return None,
            permit = self.app.explore_artwork.network.acquire() => permit.ok()?,
        };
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
        self.valid().then_some(stored)
    }

    /// Background work leaves one owner/source slot available to foreground work.
    /// Promoting a joined flight wakes the same pending admission without a new job.
    pub(super) async fn background_slot<'a>(
        &'a self,
        pool: &'a tokio::sync::Semaphore,
    ) -> Option<Option<tokio::sync::SemaphorePermit<'a>>> {
        loop {
            let changed = self.app.explore_artwork.priority_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_foreground() {
                return Some(None);
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return None,
                _ = self.admission.cancel.cancelled() => return None,
                _ = self.app.stop.cancelled() => return None,
                _ = &mut changed => continue,
                permit = pool.acquire() => return Some(Some(permit.ok()?)),
            }
        }
    }

    async fn reusable(&self) -> Option<VariantSet> {
        let storage = self.app.storage.clone();
        let account = self.account.to_owned();
        let source = self.target.source.clone();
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
    ) -> std::result::Result<VariantSet, crate::media::MediaError> {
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

    async fn transformed(&self) -> Option<(VariantSet, Vec<String>)> {
        let mut target = self.target.clone();
        target.hires |= self.is_hires();
        let fetched = super::super::source::source_bytes(self.app, &target, self.cancel).await;
        let (bytes, legacy_hashes) = if let Some(fetched) = fetched {
            fetched
        } else {
            if target.hires || !self.is_hires() {
                return None;
            }
            target.hires = true;
            super::super::source::source_bytes(self.app, &target, self.cancel).await?
        };
        // Both old thumbnail classes were accepted before adaptive sets; migrate the
        // freshest sufficient legacy bytes without imposing the smaller network class.
        target.hires |= !legacy_hashes.is_empty();
        let foreground = self.is_foreground();
        let transformed = self.encode(&target, bytes, foreground).await;
        let upgraded = self.is_hires();
        let set = match transformed {
            Ok(set) => set,
            Err(_)
                if (!legacy_hashes.is_empty() || (!target.hires && upgraded)) && self.valid() =>
            {
                target.hires |= upgraded;
                let bytes =
                    super::super::source::fetch_source(self.app, &target, self.cancel).await?;
                self.encode(&target, bytes, foreground).await.ok()?
            }
            Err(_) => return None,
        };
        Some((set, legacy_hashes))
    }

    async fn commit(&self, set: VariantSet, legacy_hashes: Vec<String>, ticket: i64) -> bool {
        let app = self.app.clone();
        let account = self.account.to_owned();
        let source = self.target.source.clone();
        let cancel = self.cancel.clone();
        let suspended = self.admission.cancel.clone();
        let cycle = self.admission.cycle;
        let start = Instant::now();
        let foreground = self.is_foreground();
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
            serde_json::json!({
                "cycle": cycle,
                "epoch": self.epoch,
                "operation": self.identity,
                "elapsedMs": start.elapsed().as_secs_f64() * 1000.0,
                "committed": committed
            }),
        );
        self.app
            .explore_artwork
            .commit_micros
            .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        committed
    }
}

fn stored_from_variant_set(set: &VariantSet) -> StoredSet {
    StoredSet {
        revision: set.revision.clone(),
        variants: set
            .variants
            .iter()
            .map(|variant| StoredVariant {
                width: variant.width,
                height: variant.height,
                encoded_bytes: variant.jpeg.len(),
            })
            .collect(),
    }
}
