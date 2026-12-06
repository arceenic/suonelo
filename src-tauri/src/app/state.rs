use super::{AppState, BookmarksSnapshot};
use crate::{
    data_folder::StorageReadiness,
    error::{AppError, Result},
    storage::BookmarkDto,
    vault::AccountDto,
};
use tauri::ipc::Channel;
use tokio_util::sync::CancellationToken;

impl AppState {
    pub(crate) fn reject_runtime_account(&mut self, epoch: u64) -> Option<AccountDto> {
        if self.account_epoch != epoch || self.closing || self.account.is_none() {
            return None;
        }
        self.clear_account();
        self.account_error = Some(AppError::new(
            "invalid_token",
            "account",
            "Qobuz rejected the saved token. Enter a replacement token.",
            false,
        ));
        let reason = self.waiting_reason();
        self.queue.account_changed(reason, true);
        Some(self.account_status())
    }

    pub fn ensure_open(&self) -> Result<()> {
        if self.closing {
            Err(AppError::new(
                "closing",
                "application",
                "The application is closing.",
                false,
            ))
        } else {
            Ok(())
        }
    }

    pub fn ensure_ready(&self) -> Result<()> {
        self.ensure_open()?;
        if !matches!(self.readiness, StorageReadiness::Ready { .. }) {
            return Err(AppError::new(
                "storage_not_ready",
                "storage",
                "Choose or reconnect a data folder first.",
                true,
            ));
        }
        Ok(())
    }

    pub fn account_state(&self) -> &'static str {
        let validating = self.validating;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let validating = validating || self.vault.is_loading();
        if validating {
            "validating"
        } else if self.account.is_some() {
            "ready"
        } else if self
            .account_error
            .as_ref()
            .is_some_and(|error| error.code == "invalid_token")
        {
            "rejected"
        } else if self.vault.credentials().is_some() {
            "unvalidated"
        } else {
            "missing"
        }
    }

    pub fn account_status(&self) -> AccountDto {
        let credentials = self.vault.credentials();
        AccountDto {
            state: self.account_state(),
            epoch: self.account_epoch,
            has_token: credentials.is_some(),
            has_saved_credentials: self.vault.has_saved_credentials(),
            has_app_id: credentials.is_some_and(|value| !value.app_id.is_empty()),
            has_secret: credentials.is_some_and(|value| !value.app_secret.is_empty()),
            #[cfg(target_os = "macos")]
            has_remembered_app_pair: self.vault.has_remembered_app_pair(),
            #[cfg(target_os = "macos")]
            can_remember_saved_app_pair: self.vault.can_remember_saved_app_pair(),
            access_mode: self
                .account
                .as_ref()
                .map_or(crate::qobuz::AccessMode::Unknown, |value| value.access_mode),
            tier_label: self
                .account_summary
                .as_ref()
                .and_then(|summary| summary.tier_label.clone()),
            masked_hint: self
                .account_summary
                .as_ref()
                .and_then(|summary| summary.masked_hint.clone()),
            auth_method: self
                .account_summary
                .as_ref()
                .and_then(|summary| summary.auth_method),
            reason_code: self
                .account_error
                .as_ref()
                .or_else(|| self.vault.load_error())
                .map(|error| error.code),
            reason: self
                .account_error
                .as_ref()
                .map(|error| error.message.clone())
                .or_else(|| self.vault.replacement_reason()),
        }
    }

    pub fn waiting_reason(&self) -> &'static str {
        match self.account_state() {
            "ready" => "Waiting to start.",
            "validating" => "Validating saved Qobuz credentials.",
            "rejected" => "Qobuz rejected the token. Enter a replacement token.",
            "unvalidated" => "Retry Qobuz account validation to start downloads.",
            _ => "Set up a Qobuz account to start downloads.",
        }
    }

    pub fn clear_account(&mut self) {
        self.search.invalidate();
        self.explore.clear();
        self.bookmark_refresh.extend(
            self.bookmark_requests
                .iter()
                .filter(|(_, epoch)| *epoch == self.account_epoch)
                .map(|(id, _)| *id),
        );
        self.account_epoch += 1;
        self.account_cancel.cancel();
        self.account_cancel = CancellationToken::new();
        self.account = None;
        self.account_summary = None;
        if let Some(attempt) = self.account_attempt.take() {
            attempt.cancel.cancel();
        }
        self.fingerprint = None;
        self.validating = false;
        self.account_error = None;
    }

    pub fn bookmark_dtos(&self) -> Vec<BookmarkDto> {
        self.bookmarks
            .values()
            .map(|bookmark| {
                let mut dto = bookmark.dto.clone();
                dto.resource_kind = Some(bookmark.key.kind);
                dto
            })
            .collect()
    }

    pub fn subscribe_bookmarks(&mut self, channel: Channel<BookmarksSnapshot>) -> Result<u32> {
        let id = channel.id();
        let initial = BookmarksSnapshot {
            revision: self.bookmarks_revision,
            bookmarks: self.bookmark_dtos(),
        };
        channel.send(initial).map_err(|_| {
            AppError::new(
                "subscription_unavailable",
                "bookmarks",
                "Live bookmark updates could not be connected.",
                true,
            )
        })?;
        self.bookmark_channels.push(channel);
        Ok(id)
    }

    pub fn unsubscribe_bookmarks(&mut self, id: u32) {
        self.bookmark_channels.retain(|channel| channel.id() != id);
    }

    pub fn bookmarks_changed(&mut self) {
        self.bookmark_activity
            .retain(|id, _| self.bookmarks.contains_key(id));
        self.bookmarks_revision += 1;
        if !self.bookmark_channels.is_empty() {
            let snapshot = BookmarksSnapshot {
                revision: self.bookmarks_revision,
                bookmarks: self.bookmark_dtos(),
            };
            self.bookmark_channels
                .retain(|channel| channel.send(snapshot.clone()).is_ok());
        }
    }
}
