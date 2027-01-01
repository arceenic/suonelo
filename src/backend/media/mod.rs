mod assets;
mod audio;
mod codec;
pub(crate) mod explore_artwork;
pub(crate) mod jpeg_rows;
pub(crate) mod metadata;
mod output_store;
mod playlist;
mod template;
mod thumbnail;
mod transfer;
mod types;

pub use assets::{
    ArtworkCache, ArtworkResolution, BookletSource, resolve_booklets, validate_cover_filename,
};
pub(crate) use audio::AudioOutput;
pub use audio::{AudioRequest, LyricsOutput};
pub use metadata::{MetadataField, embed_lyrics_in_place};
pub use output_store::{AudioReplacement, RECEIPT_SCHEMA, migrate_replacement_receipts};
pub use template::{plan_output, preview_output};
pub use types::{
    AudioFormat, DeliveredQuality, LyricsMode, MediaError, OutputOptions, ReleaseLayout,
    TransferPhase, TransferProgress,
};

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use reqwest::Client;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard, OwnedMutexGuard, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::qobuz::ResolvedTrack;
use crate::recovery::TransferContext;
use output_store::{CheckCancelled, OutputStore};

pub struct Media {
    client: OnceLock<std::result::Result<Client, ()>>,
    store: OutputStore,
    track_locks: [AsyncMutex<()>; 32],
    path_locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    processing: Semaphore,
    cover_failures: Mutex<HashMap<assets::CoverKey, MediaError>>,
    retained: Mutex<HashMap<audio::StagedKey, audio::StagedAudio>>,
    fields: Mutex<BTreeMap<String, MetadataField>>,
    thumbnails: thumbnail::ThumbnailCache,
    next_transfer_attempt: AtomicU64,
    pub(super) debug_log: Arc<crate::debug_log::DebugLog>,
}

fn build_media_client() -> Result<Client, MediaError> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("suonelo/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30))
        .https_only(true)
        .build()
        .map_err(|_| {
            MediaError::new(
                "http_client",
                "Could not initialize media networking.",
                true,
            )
        })
}

impl Media {
    pub(crate) fn advance_transfer_attempt(&self, highest: u64) {
        self.next_transfer_attempt
            .fetch_max(highest.saturating_add(1), Ordering::Relaxed);
    }

    pub(crate) fn new_lazy(db_path: PathBuf, portable_root: PathBuf) -> Self {
        Self::with_client_cell(OnceLock::new(), db_path, portable_root)
    }

    pub(crate) fn with_debug_log(mut self, debug_log: Arc<crate::debug_log::DebugLog>) -> Self {
        self.debug_log = debug_log;
        self
    }

    fn with_client_cell(
        client: OnceLock<std::result::Result<Client, ()>>,
        db_path: PathBuf,
        portable_root: PathBuf,
    ) -> Self {
        Self {
            client,
            store: OutputStore::new(db_path, portable_root),
            track_locks: std::array::from_fn(|_| AsyncMutex::new(())),
            path_locks: Mutex::new(HashMap::new()),
            processing: Semaphore::new(4),
            cover_failures: Mutex::new(HashMap::new()),
            retained: Mutex::new(HashMap::new()),
            fields: Mutex::new(BTreeMap::new()),
            thumbnails: thumbnail::ThumbnailCache::default(),
            next_transfer_attempt: AtomicU64::new(1),
            debug_log: crate::debug_log::DebugLog::inert(),
        }
    }

    pub(super) fn client(&self) -> Result<&Client, MediaError> {
        self.client
            .get_or_init(|| build_media_client().map_err(|_| ()))
            .as_ref()
            .map_err(|_| {
                MediaError::new(
                    "http_client",
                    "Could not initialize media networking.",
                    true,
                )
            })
    }

    pub(crate) fn has_retained(&self) -> bool {
        !self
            .retained
            .lock()
            .expect("media retained mutex poisoned")
            .is_empty()
    }

    pub(crate) fn retarget_storage(
        &self,
        db_path: PathBuf,
        portable_root: PathBuf,
        journal_policy: crate::storage::JournalPolicy,
    ) {
        self.store.retarget(db_path, portable_root, journal_policy);
    }

    pub fn observe_track_metadata(&self, track: &ResolvedTrack) {
        let mut observed = self.fields.lock().expect("media fields mutex poisoned");
        for field in metadata::catalog_track(track) {
            if observed.len() >= 512 && !observed.contains_key(&field.id) {
                continue;
            }
            let previous = observed
                .entry(field.id.clone())
                .or_insert_with(|| field.clone());
            previous.available = previous
                .available
                .zip(field.available)
                .map(|(old, new)| old || new)
                .or(field.available);
        }
    }

    pub fn metadata_catalog(&self) -> Vec<MetadataField> {
        let observed = self.fields.lock().expect("media fields mutex poisoned");
        let mut fields = metadata::metadata_catalog();
        for field in &mut fields {
            if let Some(seen) = observed.get(&field.id) {
                field.available = seen.available;
            }
        }
        fields.extend(
            observed
                .values()
                .filter(|field| field.id.contains('/'))
                .cloned(),
        );
        fields
    }

    pub async fn cleanup_stages(&self) -> Result<(), MediaError> {
        let retained =
            std::mem::take(&mut *self.retained.lock().expect("media retained mutex poisoned"));
        for stage in retained.into_values() {
            self.store.discard(stage.file).await;
        }
        self.store.cleanup_stages().await
    }

    pub async fn discard_retained_jobs(&self, removed: &[u64]) {
        let owners = removed
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let removed = {
            let mut retained = self.retained.lock().expect("media retained mutex poisoned");
            retained
                .extract_if(|_, source| owners.contains(&source.owner))
                .map(|(_, source)| source)
                .collect::<Vec<_>>()
        };
        for source in removed {
            self.store.discard(source.file).await;
        }
    }

    async fn lock_path(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<OwnedMutexGuard<()>, MediaError> {
        let key = crate::platform::paths::case_folded_key(path);
        let mutex = {
            let mut paths = self
                .path_locks
                .lock()
                .expect("media path locks mutex poisoned");
            if paths.len() >= 256 {
                paths.retain(|_, lock| lock.strong_count() > 0);
            }
            match paths.get(&key).and_then(Weak::upgrade) {
                Some(mutex) => mutex,
                None => {
                    let mutex = Arc::new(AsyncMutex::new(()));
                    paths.insert(key, Arc::downgrade(&mutex));
                    mutex
                }
            }
        };
        cancellable(cancel, async { Ok(mutex.lock_owned().await) }).await
    }

    pub(crate) fn wait_for_drive(
        &self,
        path: &Path,
        transfer: &TransferContext,
        cancel: &CancellationToken,
    ) -> Result<(), MediaError> {
        if transfer.wait_for_drive(path, cancel) {
            return Ok(());
        }
        cancel.check()?;
        Err(MediaError::new(
            "disk_full",
            "The output drive is paused. Free disk space and retry.",
            true,
        )
        .at_path(path))
    }
}

pub(super) use crate::platform::paths::is_reparse_or_symlink;

async fn read_media<T>(
    cancel: &CancellationToken,
    pause: &CancellationToken,
    read: impl std::future::Future<Output = Result<T, MediaError>>,
) -> Result<T, MediaError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(MediaError::cancelled()),
        _ = pause.cancelled() => Err(MediaError::new("media_paused", "Media transfer paused.", true)),
        result = read => result,
    }
}

async fn lock<'a, T: std::hash::Hash + ?Sized>(
    locks: &'a [AsyncMutex<()>; 32],
    key: &T,
    cancel: &CancellationToken,
) -> Result<MutexGuard<'a, ()>, MediaError> {
    use std::hash::{BuildHasher, RandomState};
    // Use a stable process-local key mapping so identical paths serialize commits.
    static HASHER: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
    let hash = HASHER.get_or_init(RandomState::new).hash_one(key);
    cancellable(cancel, async {
        Ok(locks[hash as usize % locks.len()].lock().await)
    })
    .await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, MediaError> + Send + 'static,
) -> Result<T, MediaError> {
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        MediaError::new(
            "media_task",
            "The media processing step could not finish.",
            true,
        )
    })?
}

async fn cancellable<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T, MediaError>>,
) -> Result<T, MediaError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(MediaError::cancelled()),
        result = work => result,
    }
}

async fn existing_root(root: &Path) -> Result<PathBuf, MediaError> {
    if !root.is_absolute() {
        return Err(MediaError::new(
            "output_location",
            "Choose an absolute output location.",
            false,
        ));
    }
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(MediaError::disk)?;
    if !tokio::fs::metadata(&root)
        .await
        .is_ok_and(|info| info.is_dir())
    {
        return Err(MediaError::new(
            "output_location",
            "The output location must be an existing folder.",
            true,
        ));
    }
    Ok(root)
}

async fn copy_stage(
    source: &Path,
    target: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let source = source.to_owned();
    let target = target.to_owned();
    let cancel = cancel.clone();
    blocking(move || {
        use std::io::{Read, Write};
        let mut reader = std::fs::File::open(&source).map_err(MediaError::disk)?;
        let mut writer = std::fs::OpenOptions::new()
            .truncate(true)
            .write(true)
            .open(&target)
            .map_err(MediaError::disk)?;
        let mut buffer = vec![0_u8; 256 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(MediaError::cancelled());
            }
            let count = reader.read(&mut buffer).map_err(MediaError::disk)?;
            if count == 0 {
                break;
            }
            writer
                .write_all(&buffer[..count])
                .map_err(MediaError::disk)?;
        }
        writer.flush().map_err(MediaError::disk)
    })
    .await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(feature = "artwork-qualification")]
    pub(crate) use super::transfer::qualification::DownloadLoad;

    impl Media {
        pub fn new(client: Client, db_path: PathBuf, portable_root: PathBuf) -> Self {
            Self::with_client_cell(OnceLock::from(Ok(client)), db_path, portable_root)
        }

        pub(crate) fn is_client_initialized(&self) -> bool {
            self.client.get().is_some()
        }

        pub(crate) async fn bench_vorbis_cover(
            &self,
            source: &Path,
            staging_dir: &Path,
        ) -> Result<usize, MediaError> {
            assets::bench_vorbis_cover(self, source, staging_dir).await
        }

        pub(crate) async fn bench_codec_encode(
            input: &Path,
            output: &Path,
            cancel: &CancellationToken,
        ) -> Result<(), MediaError> {
            codec::encode(input, output, cancel).await
        }

        pub(crate) async fn bench_codec_verify(
            path: &Path,
            cancel: &CancellationToken,
        ) -> Result<(), MediaError> {
            codec::verify(path, cancel).await
        }
    }

    #[test]
    fn lazy_media_defers_http_client_construction_until_first_use() {
        let dir = tempfile::tempdir().unwrap();
        let media = Media::new_lazy(dir.path().join("db.sqlite3"), dir.path().to_path_buf());
        assert!(!media.is_client_initialized());
        let _ = media.client().unwrap();
        assert!(media.is_client_initialized());
    }

    #[tokio::test]
    async fn paused_response_read_yields_its_permit_and_does_not_consume_a_ready_chunk() {
        use futures_util::poll;
        use std::pin::pin;
        let recovery = Arc::new(crate::recovery::Recovery::default());
        let transfer = recovery.transfer(1, 0, 1, |_| {});
        let cancel = CancellationToken::new();
        let permit = transfer.acquire("example.test", &cancel).await.unwrap();
        let (send, recv) = tokio::sync::oneshot::channel::<&str>();
        let mut read = pin!(async {
            let permit = permit;
            read_media(&cancel, &permit.pause, async { Ok(recv.await.unwrap()) }).await
        });
        assert!(poll!(&mut read).is_pending());
        send.send("payload").unwrap();
        recovery.set_media_paused(true);
        assert_eq!(read.await.unwrap_err().code, "media_paused");
        recovery.set_media_paused(false);
        let mut resumed = pin!(transfer.acquire("example.test", &cancel));
        assert!(matches!(
            poll!(&mut resumed),
            std::task::Poll::Ready(Some(_))
        ));
    }
}
