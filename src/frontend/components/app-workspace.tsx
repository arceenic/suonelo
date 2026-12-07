import { CirclePause, Play } from "lucide-react";
import { useCallback } from "react";
import { desktop } from "@/lib/desktop";
import { canRetryKeyring, isMac } from "@/lib/platform";
import type { AppModel } from "@/lib/use-app";
import { AudioPlayerBar } from "./audio-player-bar";
import { Explore } from "./explore";
import { GeneralSettings } from "./general-settings";
import { AddLinkButton, Bookmarks, Downloads } from "./library";
import { accountLabels, SettingsPage } from "./settings";
import { Button, ValidationButton } from "./ui/primitives";

const previewNotice = "Qobuz offers MP3 previews for this account. Audio downloads will save previews where available.";

export function AppWorkspace({ app }: { app: AppModel }) {
  const { mainRef, view, subtitle, ready, resetSettings, queue, clearDownloads, pauseBusy, setPauseBusy,
    run, acceptQueue, addLinkLauncher, setPrompt, startupError, account, settings, dataFolder, accountMessage,
    validation, validate, setSection, setView, notify, appRoot, flush, filter, expanded, toggleExpanded,
    downloadsActions, player, previewLyrics, bookmarks, selected, toggleSelected, deselectBookmarks,
    bookmarkDownload, resetVersion, section, patch, effectiveTheme, saveStatus, metadata, openFolderMove,
    pending, retryKeyringAccess, focusSignInWindow, removeCredentials, cancelValidation, clearAccountMessage,
    authPhase, accountErrorCode, accountCommitRevision } = app;
  const openAccountSetup = useCallback(() => setPrompt({ kind: "setup" }), [setPrompt]);
  const handlePlayTrack = useCallback(
    (jobId: number, fileId: number, trigger?: HTMLElement | null) => void player.playReleaseTrack(jobId, fileId, trigger),
    [player.playReleaseTrack],
  );
  const handleRetryLyrics = useCallback(
    (jobId: number, fileId: number) => run(() => desktop.retryTrackLyrics(jobId, fileId)),
    [run],
  );
  return (
      <div className="preview-content">
        <main ref={mainRef}>
          <header className="pagehead" data-motion-surface>
            <div><h1>{view}</h1><p className="subtitle" role={view === "Settings" ? "status" : undefined}>{subtitle}</p></div>
            {ready && <div className="actions">
              {view === "Settings" ? <Button className="danger" data-action="reset-settings" onClick={resetSettings}>Reset settings</Button>
                : <>
                  {view === "Downloads" && queue.jobs.length > 0 && (
                    <Button className="danger with-icon" disabled={!queue.canClear} onClick={clearDownloads}>Clear all</Button>
                  )}
                  {view === "Downloads" && queue.canPause && <Button className="with-icon" disabled={pauseBusy} onClick={() => {
                    setPauseBusy(true);
                    void run(async () => acceptQueue(await desktop.setQueuePaused(!queue.paused)))
                      .finally(() => setPauseBusy(false));
                  }}>
                    {queue.paused ? <Play className="icon" aria-hidden /> : <CirclePause className="icon" aria-hidden />}
                    {queue.paused ? "Resume" : "Pause"}
                  </Button>}
                  {view !== "Explore" && <AddLinkButton ref={addLinkLauncher} onClick={() => setPrompt({ kind: "add" })} />}
                </>}
            </div>}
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
                      disabled={!!validation} onClick={() => void validate(undefined, "notice")} />
                  ) : account.state !== "validating" && (
                    <Button onClick={() => setPrompt({ kind: "setup" })}>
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
                  download={bookmarkDownload}
                  remove={ids => void run(() => desktop.removeBookmarks(ids), "Selected bookmarks removed.")}
                  retry={id => void run(() => desktop.retryBookmark(id))}
                  clear={() => setPrompt({
                    kind: "confirm", title: "Clear bookmarks?", description: "This removes every saved bookmark.",
                    label: "Clear all", action: () => desktop.clearBookmarks(),
                  })}
                />
              )}
              {view === "Settings" && (
                <SettingsPage key={resetVersion} section={section} select={setSection} settings={settings} patch={patch} theme={effectiveTheme}
                  modePending={queue.requestedMode !== queue.effectiveMode}
                  retryTheme={settings.theme == null && saveStatus === "Settings could not be saved." ? () => void flush().catch(() => undefined) : undefined}
                  metadata={metadata} account={account} notify={notify}
                  general={<GeneralSettings settings={settings} patch={patch} folder={dataFolder} changeFolder={openFolderMove} />}
                  pending={Boolean(pending.length)} apply={() => void run(async () => {
                    await flush();
                    await desktop.applySettingsToPending(pending);
                  }, "Applied current settings to queued jobs.")}
                  accountActions={{
                    validate, signIn: () => void validate(undefined, "settings", "email"),
                    retryKeyring: canRetryKeyring(account.reasonCode) ? retryKeyringAccess : undefined,
                    focusHosted: () => void focusSignInWindow(),
                    remove: removeCredentials, cancel: () => void cancelValidation(), clearMessage: clearAccountMessage,
                    busy: !!validation, validating: validation?.origin === "settings" && validation.processing,
                    signingIn: validation?.origin === "settings" && validation.method === "email",
                    authPhase: validation?.origin === "settings" ? authPhase : null,
                    message: accountMessage, errorCode: accountErrorCode ?? account.reasonCode, commitRevision: accountCommitRevision,
                  }} />
              )}
            </>
          )}
        </main>
        <AudioPlayerBar
          snapshot={player.snapshot}
          open={player.open}
          launchFocus={player.launchFocus}
          devices={player.devices}
          refreshDevices={() => void player.refreshDevices()}
          onTogglePause={() => void player.togglePause()}
          onSeek={ms => void player.seek(ms)}
          onNext={() => void player.next()}
          onPrevious={() => void player.previous()}
          onStop={() => void player.stop()}
          onSetVolume={(vol, persist) => void player.setVolume(vol, persist)}
          onToggleMute={() => void player.toggleMute()}
          onSetOutput={(device, bitPerfect) => void player.setOutput(device, bitPerfect)}
          onBackToDownloads={() => setView("Downloads")}
        />
      </div>
  );
}
