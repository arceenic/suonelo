import dynamic from "next/dynamic";
import { useCallback, useEffect, useState } from "react";
import type { AppModel } from "@/lib/use-app";
import { canRetryKeyring, isMac } from "@/lib/platform";
import { Confirmation } from "./dialogs";

const CatalogSearch = dynamic(() => import("./catalog-search").then(m => m.CatalogSearch), { ssr: false });
const AddLinks = dynamic(() => import("./add-links-dialog").then(m => m.AddLinks), { ssr: false });
const AccountSetupDialog = dynamic(() => import("./account-connect-form").then(m => m.AccountSetupDialog), { ssr: false });
const SetupWizard = dynamic(() => import("./setup-wizard").then(m => m.SetupWizard), { ssr: false });
const DataFolderDialog = dynamic(() => import("./data-folder-dialog").then(m => m.DataFolderDialog), { ssr: false });
const LyricsModal = dynamic(() => import("./lyrics-modal").then(m => m.LyricsModal), { ssr: false });
const DebugLogExportDialog = dynamic(() => import("./debug-log-export-dialog").then(m => m.DebugLogExportDialog), { ssr: false });

export function AppDialogs({ app }: { app: AppModel }) {
  const { ready, account, searchOpen, prompt, exitConfirmation, closeSearch, flush, handleSearchSubmit,
    settings, dismiss, submission, effectiveMode, effectiveTheme, wizardOpen, dataFolder, applyBootstrap,
    setWizardOpen, validate, cancelValidation, validation, authPhase, accountMessage, accountErrorCode,
    retryKeyringAccess, focusSignInWindow, folderFlow, setFolderFlow, setPrompt, lyricsTarget, plan, decide,
    setLyricsTarget, debugExportOpen, setDebugExportOpen, refreshDebugLogStatus, notify, activeTrack, player } = app;
  const [searchMounted, setSearchMounted] = useState(false);

  useEffect(() => {
    if (searchOpen) setSearchMounted(true);
  }, [searchOpen]);

  const closeLyrics = useCallback(() => setLyricsTarget(null), [setLyricsTarget]);
  const closeDebugExport = useCallback(() => setDebugExportOpen(false), [setDebugExportOpen]);
  const handleDebugExported = useCallback(() => {
    setDebugExportOpen(false);
    refreshDebugLogStatus();
  }, [refreshDebugLogStatus, setDebugExportOpen]);

  return (
    <>
      {ready && searchMounted && (
        <CatalogSearch key={account?.epoch ?? 0} open={searchOpen && (!prompt || exitConfirmation)} close={closeSearch}
          account={account} beforeQueue={flush} onSubmit={handleSearchSubmit} />
      )}
      {prompt?.kind === "add" && settings && (
        <AddLinks close={dismiss} onSuccess={submission} beforeQueue={flush}
          initialQuality={settings.quality} allowFallback={settings.allowFallback}
          previewOnly={account?.accessMode === "preview"} tokenForm={isMac && account?.accessMode === "unknown"}
          mode={`${effectiveMode}:${effectiveTheme}`} />
      )}
      {wizardOpen && dataFolder && (
        <SetupWizard
          folder={dataFolder}
          save={boot => applyBootstrap(boot, effectiveMode === "dark")}
          close={() => setWizardOpen(false)}
          accountState={account?.state}
          account={{
            finish: input => void validate(input, "setup"),
            signIn: () => void validate(undefined, "setup", "email"),
            cancel: () => void cancelValidation(),
            busy: validation?.origin === "setup",
            validating: validation?.origin === "setup" && validation.processing,
            signingIn: validation?.origin === "setup" && validation.method === "email",
            authPhase: validation?.origin === "setup" ? authPhase : null,
            reason: account?.reason,
            message: accountMessage,
            errorCode: accountErrorCode ?? account?.reasonCode,
            hasSavedToken: account?.hasToken,
            retryKeyring: canRetryKeyring(account?.reasonCode) ? retryKeyringAccess : undefined,
            focusHosted: () => void focusSignInWindow(),
          }}
        />
      )}
      {folderFlow && dataFolder && (
        <DataFolderDialog
          flow={folderFlow}
          folder={dataFolder}
          save={boot => { applyBootstrap(boot, effectiveMode === "dark"); setFolderFlow(null); }}
          close={() => { if (folderFlow !== "offline") setFolderFlow(null); }}
        />
      )}
      {!wizardOpen && !folderFlow && (prompt?.kind === "setup" || (isMac && prompt?.kind === "confirm" && prompt.restore?.kind === "setup")) && (
        <AccountSetupDialog finish={input => void validate(input, "setup")}
          signIn={() => void validate(undefined, "setup", "email")} cancel={() => void cancelValidation()}
          close={() => { void cancelValidation(); dismiss(); }}
          busy={validation?.origin === "setup"} validating={validation?.origin === "setup" && validation.processing}
          signingIn={validation?.origin === "setup" && validation.method === "email"}
          authPhase={validation?.origin === "setup" ? authPhase : null}
          reason={account?.reason} message={accountMessage} errorCode={accountErrorCode ?? account?.reasonCode} hasSavedToken={account?.hasToken}
          retryKeyring={canRetryKeyring(account?.reasonCode) ? retryKeyringAccess : undefined}
          focusHosted={() => void focusSignInWindow()} />
      )}
      {prompt?.kind === "confirm" && (
        <Confirmation key={prompt.title} title={prompt.title} description={prompt.description} label={prompt.label}
          cancelLabel={prompt.cancelLabel} destructive={prompt.destructive}
          validateAccount={prompt.accountValidation}
          confirm={async () => { await prompt.action(); if (!prompt.accountValidation) dismiss(); }}
          close={async () => { await prompt.decline?.(); setPrompt(prompt.restore ?? null); }} />
      )}
      {!prompt && !searchOpen && !wizardOpen && !folderFlow && !lyricsTarget && !debugExportOpen && plan && (
        <Confirmation key={`${plan.id}:${plan.planRevision}`} title={`Download ${plan.trackCount} ${plan.unit === "pdfs" ? "booklets" : "tracks"}?`}
          description="Transfers will wait for your confirmation."
          label="Start downloads" confirm={() => decide(plan, true)} close={() => decide(plan, false)} />
      )}
      {lyricsTarget && (
        <LyricsModal
          target={lyricsTarget}
          onClose={closeLyrics}
          activeTrack={activeTrack}
          durationMs={player.snapshot.durationMs}
          onSeek={player.seek}
        />
      )}
      {debugExportOpen && (
        <DebugLogExportDialog
          flush={flush}
          notify={notify}
          close={closeDebugExport}
          onExported={handleDebugExported}
        />
      )}
    </>
  );
}
