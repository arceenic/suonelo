use super::{Phase, PowerEvent};
use crate::app::App;
use std::sync::Arc;
use tauri::Emitter;
use tokio::sync::mpsc;

fn emit(app: &App) {
    if let Some(handle) = app.handle.get() {
        let _ = handle.emit("application-lifecycle", app.lifecycle.snapshot());
    }
}

impl App {
    pub(crate) fn retry_connection(&self) -> crate::error::Result<()> {
        let state = self.state();
        state.ensure_open()?;
        self.qobuz.retry_connection();
        self.lifecycle.retry_queue_validation();
        drop(state);
        self.wake_scheduler();
        Ok(())
    }

    pub(crate) fn set_visible(self: &Arc<Self>, visible: bool) {
        if self.lifecycle.set_visible(visible) && visible {
            let mut state = self.state();
            crate::explore::spawn_prefetch(self.clone(), &mut state);
        }
    }
}

pub(super) async fn run(app: Arc<App>, mut events: mpsc::UnboundedReceiver<(PowerEvent, u64)>) {
    loop {
        let event = tokio::select! {
            biased;
            _ = app.stop.cancelled() => return,
            event = events.recv() => event,
        };
        let Some((event, cycle)) = event else {
            return;
        };
        match event {
            PowerEvent::Suspend => suspend(&app, cycle).await,
            PowerEvent::Resume => resume(&app, cycle).await,
        }
    }
}

pub(super) async fn suspend(app: &Arc<App>, cycle: u64) {
    let snapshot = app.lifecycle.snapshot();
    if snapshot.cycle != cycle || snapshot.phase != Phase::Suspending {
        return;
    }
    app.qobuz.recovery().set_suspended(true);
    let dispatch = {
        let mut state = app.state();
        state.explore.cancel_pending();
        state.queue.with_dispatch(|queue| queue.suspend()).1
    };
    dispatch.flush(app);
    emit(app);
    app.wake_scheduler();
    app.debug_log.record(
        crate::debug_log::LogStatus::Info,
        crate::debug_log::LogCategory::System,
        crate::debug_log::DebugLogVerbosity::Standard,
        "System suspending",
        None,
        None,
    );
    let player = app.player.clone();
    match tokio::task::spawn_blocking(move || player.suspend()).await {
        Ok(Ok(_)) => {}
        result => {
            app.debug_log.record(
                crate::debug_log::LogStatus::Warning,
                crate::debug_log::LogCategory::System,
                crate::debug_log::DebugLogVerbosity::Minimal,
                "Sleep audio release failed",
                Some(format!("{result:?}")),
                None,
            );
            eprintln!("Sleep audio release failed: {result:?}");
        }
    }
    app.checkpoint_queue().await;
    app.lifecycle.suspended(cycle);
    emit(app);
}

pub(super) async fn resume(app: &Arc<App>, cycle: u64) {
    let snapshot = app.lifecycle.snapshot();
    if snapshot.cycle != cycle || snapshot.phase != Phase::Resuming {
        return;
    }
    // UI and account validation become usable even when storage/account is not
    // ready. Queue admission stays closed until the normal scheduler validates
    // the current account and mounted destination, on their state notifications.
    if !app.lifecycle.reopen(cycle) {
        return;
    }
    app.qobuz.recovery().set_suspended(false);
    app.debug_log.record(
        crate::debug_log::LogStatus::Info,
        crate::debug_log::LogCategory::System,
        crate::debug_log::DebugLogVerbosity::Standard,
        "System resumed",
        None,
        None,
    );
    app.player.wake();
    app.wake_scheduler();
    emit(app);
    let mut state = app.state();
    crate::explore::spawn_prefetch(app.clone(), &mut state);
}
