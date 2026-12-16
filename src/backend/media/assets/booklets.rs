use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::{
    Media, MediaError, TransferProgress, blocking, output_store::Receipt, template::sanitize,
};
use super::{
    secure_url,
    validate::{extra_directory, verify_pdf},
};
use crate::recovery::TransferContext;

const BOOKLET_LIMIT: u64 = 128 * 1024 * 1024;

#[derive(Clone)]
pub struct BookletSource {
    pub id: String,
    pub name: String,
    url: Option<Url>,
}

pub fn resolve_booklets(album: &Value, safe_mode: bool) -> Vec<BookletSource> {
    let mut seen = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut unnamed = 0;
    album["goodies"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, entry)| {
            if entry["file_format_id"].as_u64() != Some(21)
                && entry["file_format_id"].as_str() != Some("21")
            {
                return None;
            }
            let url = secure_url(&entry["url"]);
            let key = url
                .as_ref()
                .map(|url| format!("{}{}", url.host_str().unwrap_or_default(), url.path()))
                .unwrap_or_else(|| format!("unavailable:{index}"));
            if !seen.insert(key.clone()) {
                return None;
            }
            let id = hex::encode(Sha256::digest(key.as_bytes()));
            let title = ["title", "name", "file_name"]
                .into_iter()
                .find_map(|key| entry[key].as_str().filter(|title| !title.trim().is_empty()))
                .map(|title| {
                    let title = title.to_lowercase();
                    sanitize(title.strip_suffix(".pdf").unwrap_or(&title), safe_mode)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join("_")
                })
                .filter(|title| !title.is_empty());
            let name = unique_booklet_name(title.as_deref(), &mut counts, &mut unnamed, &mut names);
            Some(BookletSource { id, name, url })
        })
        .collect()
}

fn unique_booklet_name(
    title: Option<&str>,
    counts: &mut BTreeMap<String, usize>,
    unnamed: &mut usize,
    names: &mut BTreeSet<String>,
) -> String {
    loop {
        let candidate = if let Some(title) = title {
            let count = counts.entry(title.to_owned()).or_default();
            *count += 1;
            if *count == 1 {
                format!("{title}.pdf")
            } else {
                format!("{title}_{count:02}.pdf")
            }
        } else {
            *unnamed += 1;
            format!("booklet_{:02}.pdf", *unnamed)
        };
        if names.insert(candidate.clone()) {
            return candidate;
        }
    }
}

impl Media {
    pub async fn download_booklet(
        &self,
        source: &BookletSource,
        album_id: &str,
        directory: &Path,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        progress: impl Fn(TransferProgress) + Send + Sync,
    ) -> Result<PathBuf, MediaError> {
        let result = self
            .fetch_booklet(source, album_id, directory, transfer, cancel, &progress)
            .await;
        result.inspect_err(|error| {
            if error.code == "disk_full" {
                transfer.disk_full(error.path.as_deref().unwrap_or(directory));
            }
        })
    }

    async fn fetch_booklet(
        &self,
        source: &BookletSource,
        album_id: &str,
        directory: &Path,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        progress: &(impl Fn(TransferProgress) + Send + Sync),
    ) -> Result<PathBuf, MediaError> {
        use super::super::output_store::CheckCancelled;
        cancel.check()?;
        let url = source.url.as_ref().ok_or_else(|| {
            MediaError::new(
                "booklet_unavailable",
                "Qobuz did not provide a usable URL for the booklet.",
                true,
            )
        })?;
        let directory = extra_directory(directory).await?;
        let target = directory.join(&source.name);
        let _path_lock = self.lock_path(&target, cancel).await?;
        let receipt = Receipt {
            kind: "booklet",
            identity: album_id.to_owned(),
            variant: source.id.clone(),
        };
        if self.store.verify(&target, &receipt, cancel).await? {
            return Ok(target);
        }
        self.wait_for_drive(&target, transfer, cancel)?;
        let stage = self.store.stage(&directory, ".pdf").await?;
        let budget = transfer.budget();
        let prepared = async {
            self.stream_asset(
                url,
                &stage,
                BOOKLET_LIMIT,
                transfer,
                &budget,
                cancel,
                progress,
            )
            .await?;
            blocking({
                let path = stage.path().to_owned();
                move || verify_pdf(&path)
            })
            .await
        }
        .await;
        if let Err(error) = prepared {
            self.store.discard(stage).await;
            return Err(error.at_path(&target));
        }
        self.wait_for_drive(&target, transfer, cancel)?;
        self.store.publish(stage, &target, &receipt, cancel).await?;
        Ok(target)
    }
}
