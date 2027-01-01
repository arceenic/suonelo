import { CirclePause, Play } from "lucide-react";
import dynamic from "next/dynamic";
import { useCallback, useMemo } from "react";
import { accountLabels } from "@/lib/app-types";
import { desktop } from "@/lib/desktop";
import { canRetryKeyring, isMac } from "@/lib/platform";
import type { AppModel } from "@/lib/use-app";
import { AudioPlayerBar } from "./audio-player-bar";
import { AddLinkButton, Downloads } from "./library";
import { Button, ValidationButton } from "./ui/primitives";

const Bookmarks = dynamic(() => import("./bookmarks").then(m => m.Bookmarks), { ssr: false });
const Explore = dynamic(() => import("./explore").then(m => m.Explore), { ssr: false });
const SettingsPage = dynamic(() => import("./settings").then(m => m.SettingsPage), { ssr: false });
const GeneralSettings = dynamic(() => import("./general-settings").then(m => m.GeneralSettings), { ssr: false });
const DebugSettings = dynamic(() => import("./debug-settings").then(m => m.DebugSettings), { ssr: false });
const preloadAddLinks = () => { void import("./add-links-dialog"); };

const previewNotice = "Qobuz offers MP3 previews for this account. Audio downloads will save previews where available.";

export function AppWorkspace({ app }: { app: AppModel }) {
  const { mainRef, view, subtitle, ready, resetSettings, queue, clearDownloads, pauseBusy, setPauseBusy,
    run, acceptQueue, addLinkLauncher, setPrompt, startupError, account, settings, dataFolder, accountMessage,
    validation, validate, setSection, setView, notify, appRoot, flush, filter, expanded, toggleExpanded,
    downloadsActions, player, previewLyrics, bookmarks, selected, toggleSelected, deselectBookmarks,
    bookmarkDownload, resetVersion, section, patch, effectiveTheme, saveStatus, metadata, openFolderMove,
    debugLogStatus, setDebugLogStatus, refreshDebugLogStatus, setDebugExportOpen,
    pending, retryKeyringAccess, focusSignInWindow, removeCredentials, cancelValidation, clearAccountMessage,
    authPhase, accountErrorCode, accountCommitRevision } = app;

  const openAccountSetup = useCallback(() => setPrompt({ kind: "setup" }), [setPrompt]);
  const openAddLinks = useCallback(() => setPrompt({ kind: "add" }), [setPrompt]);
  const backToDownloads = useCallback(() => setView("Downloads"), [setView]);
  const handlePlayTrack = useCallback(
    (jobId: number, fileId: number, trigger?: HTMLElement | null) => void player.playReleaseTrack(jobId, fileId, trigger),
    [player.playReleaseTrack],
  );
  const handleRetryLyrics = useCallback(
    (jobId: number, fileId: number) => run(() => desktop.retryTrackLyrics(jobId, fileId)),
    [run],
  );
  const handleRemoveBookmarks = useCallback(
    (ids: number[]) => void run(() => desktop.removeBookmarks(ids), "Selected bookmarks removed."),
    [run],
  );
  const handleRetryBookmark = useCallback(
    (id: number) => void run(() => desktop.retryBookmark(id)),
    [run],
  );
  const handleClearBookmarks = useCallback(() => setPrompt({
    kind: "confirm", title: "Clear bookmarks?", description: "This removes every saved bookmark.",
    label: "Clear all", action: () => desktop.clearBookmarks(),
  }), [setPrompt]);
  const handleOpenDebugExport = useCallback(() => setDebugExportOpen(true), [setDebugExportOpen]);
  const handleRequestClearDebug = useCallback(() => setPrompt({
    kind: "confirm",
    destructive: true,
    title: "Clear active debug log?",
    description: "This removes all entries from the current debug log file. Backups from previous Suonelo versions will be kept.",
    label: "Clear logs",
    action: async () => {
      await flush();
      const next = await desktop.clearDebugLogs();
      setDebugLogStatus(next);
      notify("Active debug log cleared.", "info");
    },
  }), [flush, notify, setDebugLogStatus, setPrompt]);
  const handleApplyPending = useCallback(() => void run(async () => {
    await flush();
    await desktop.applySettingsToPending(pending);
  }, "Applied current settings to queued jobs."), [flush, pending, run]);
  const retryTheme = useMemo(
    () => settings?.theme == null && saveStatus === "Settings could not be saved."
      ? () => void flush().catch(() => undefined)
      : undefined,
    [flush, saveStatus, settings?.theme],
  );
  const accountActions = useMemo(() => ({
    validate,
    signIn: () => void validate(undefined, "settings", "email"),
    retryKeyring: canRetryKeyring(account?.reasonCode) ? retryKeyringAccess : undefined,
    focusHosted: () => void focusSignInWindow(),
    remove: removeCredentials,
    cancel: () => void cancelValidation(),
    clearMessage: clearAccountMessage,
    busy: Boolean(validation),
    validating: validation?.origin === "settings" && validation.processing,
    signingIn: validation?.origin === "settings" && validation.method === "email",
    authPhase: validation?.origin === "settings" ? authPhase : null,
    message: accountMessage,
    errorCode: accountErrorCode ?? account?.reasonCode,
    commitRevision: accountCommitRevision,
  }), [account?.reasonCode, accountCommitRevision, accountErrorCode, accountMessage, authPhase,
    cancelValidation, clearAccountMessage, focusSignInWindow, removeCredentials, retryKeyringAccess, validate, validation]);

  return (
    <div className="preview-content">
      <main ref={mainRef}>
        <header className="pagehead" data-motion-surface>
          <div><h1>{view}</h1><p className="subtitle" role={view === "Settings" ? "status" : undefined}>{subtitle}</p></div>
          {ready && (
            <div className="actions">
              {view === "Settings" ? (
                <Button className="danger" data-action="reset-settings" onClick={resetSettings}>Reset settings</Button>
              ) : (
                <>
                  {view === "Downloads" && queue.jobs.length > 0 && (
                    <Button className="danger with-icon" disabled={!queue.canClear} onClick={clearDownloads}>Clear all</Button>
                  )}
                  {view === "Downloads" && queue.canPause && (
                    <Button className="with-icon" disabled={pauseBusy} onClick={() => {
                      setPauseBusy(true);
                      void run(async () => acceptQueue(await desktop.setQueuePaused(!queue.paused)))
                        .finally(() => setPauseBusy(false));
                    }}>
                      {queue.paused ? <Play className="icon" aria-hidden /> : <CirclePause className="icon" aria-hidden />}
                      {queue.paused ? "Resume" : "Pause"}
                    </Button>
                  )}
                  {view !== "Explore" && (
                    <AddLinkButton ref={addLinkLauncher} onMouseEnter={preloadAddLinks} onFocus={preloadAddLinks} onClick={openAddLinks} />
                  )}
                </>
              )}
            </div>
          )}
        </header>
        {startupError && (
          <section className="panel config" role="alert">
            <h2>Desktop connection unavailable</h2>
            <p>{startupError}</p>
            <Button onClick={() => window.location.reload()}>Retry</Button>
          </section>
        )}
        {!ready && !startupError && <div className="panel empty" role="status">Loading the desktop session…</div>}
        {ready && account && settings && dataFolder && (
          <>
            {view !== "Settings" && account.state !== "ready" && (
              <div className="session-notice notice">
                <span>{accountMessage || account.reason || `${accountLabels[account.state]}. Login to your account to get started.`}</span>
                {account.state === "unvalidated" ? (
                  <ValidationButton label="Retry validation" validating={validation?.origin === "notice" && validation.processing}
                    disabled={Boolean(validation)} onClick={() => void validate(undefined, "notice")} />
                ) : account.state !== "validating" && (
                  <Button onClick={openAccountSetup}>
                    {account.state === "rejected" ? "Replace token" : "Set up account"}
                  </Button>
                )}
              </div>
            )}
            {view === "Downloads" && account.state === "ready" && account.accessMode === "preview" && (
              <div className="session-notice notice" role="status">
                {isMac ? <span>{previewNotice}</span> : previewNotice}
              </div>
            )}
            {view !== "Settings" && settings.outputMissing && (
              <div className="session-notice notice">
                <span>The download destination is unavailable.</span>
                <Button onClick={() => { setSection("Output"); setView("Settings"); }}>Choose a destination</Button>
              </div>
            )}
            {view === "Explore" && (
              <Explore account={account} notify={notify} scrollPane={mainRef} portal={appRoot}
                beforeQueue={flush} onSetupAccount={openAccountSetup} />
            )}
            {view === "Downloads" && (
              <>
                {queue.recovery?.retryConnection ? (
                  <div className="session-notice notice">
                    <span role="status">Qobuz requests are waiting for a connection check.</span>
                    <Button onClick={() => void run(() => desktop.retryConnection())}>Retry connection</Button>
                  </div>
                ) : queue.recovery?.cooldownSeconds ? (
                  <p className="session-notice notice" role="status">
                    Qobuz rate limit. New API requests resume in {queue.recovery.cooldownSeconds} s.
                  </p>
                ) : queue.recovery?.workerCap ? (
                  <p className="session-notice notice" role="status">
                    Connection recovery limits the app to {queue.recovery.workerCap} active {queue.recovery.workerCap === 1 ? "operation" : "operations"}.
                  </p>
                ) : null}
                <Downloads jobs={queue.jobs} paused={queue.paused} filter={filter} expanded={expanded} toggle={toggleExpanded}
                  tooltipContainer={appRoot} actions={downloadsActions}
                  onPlayTrack={handlePlayTrack}
                  onPreviewLyrics={previewLyrics}
                  onRetryLyrics={handleRetryLyrics} />
              </>
            )}
            {view === "Bookmarks" && (
              <Bookmarks
                bookmarks={bookmarks} selected={selected} toggle={toggleSelected} deselect={deselectBookmarks}
                download={bookmarkDownload} remove={handleRemoveBookmarks} retry={handleRetryBookmark} clear={handleClearBookmarks}
              />
            )}
            {view === "Settings" && (
              <SettingsPage key={resetVersion} section={section} select={setSection} settings={settings} patch={patch} theme={effectiveTheme}
                modePending={queue.requestedMode !== queue.effectiveMode}
                retryTheme={retryTheme}
                metadata={metadata} account={account} notify={notify}
                general={section === "General"
                  ? <GeneralSettings settings={settings} patch={patch} folder={dataFolder} changeFolder={openFolderMove} />
                  : null}
                debug={section === "Debug" ? (
                  <DebugSettings
                    settings={settings}
                    patch={patch}
                    flush={flush}
                    status={debugLogStatus}
                    onRefreshStatus={refreshDebugLogStatus}
                    onOpenExport={handleOpenDebugExport}
                    onRequestClear={handleRequestClearDebug}
                  />
                ) : null}
                pending={pending.length > 0}
                apply={handleApplyPending}
                accountActions={accountActions} />
            )}
          </>
        )}
      </main>
      <AudioPlayerBar
        snapshot={player.snapshot}
        open={player.open}
        launchFocus={player.launchFocus}
        devices={player.devices}
        refreshDevices={player.refreshDevices}
        onTogglePause={player.togglePause}
        onSeek={player.seek}
        onNext={player.next}
        onPrevious={player.previous}
        onStop={player.stop}
        onSetVolume={player.setVolume}
        onToggleMute={player.toggleMute}
        onSetOutput={player.setOutput}
        onBackToDownloads={backToDownloads}
      />
    </div>
  );
}
