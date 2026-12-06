import type { AppModel } from "@/lib/use-app";
import { canRetryKeyring, isMac } from "@/lib/platform";
import { AccountSetupDialog, AddLinks, Confirmation } from "./dialogs";
import { CatalogSearch } from "./catalog-search";
import { DataFolderDialog } from "./data-folder-dialog";
import { LyricsModal } from "./lyrics-modal";
import { SetupWizard } from "./setup-wizard";

export function AppDialogs({ app }: { app: AppModel }) {
  const { ready, account, searchOpen, prompt, exitConfirmation, closeSearch, flush, handleSearchSubmit,
    settings, dismiss, submission, effectiveMode, effectiveTheme, wizardOpen, dataFolder, applyBootstrap,
    setWizardOpen, validate, cancelValidation, validation, authPhase, accountMessage, accountErrorCode,
    retryKeyringAccess, focusSignInWindow, folderFlow, setFolderFlow, setPrompt, lyricsTarget, plan, decide,
    setLyricsTarget, activeTrack, player } = app;
  return <>
      {ready && <CatalogSearch key={account?.epoch ?? 0} open={searchOpen && (!prompt || exitConfirmation)} close={closeSearch}
        account={account} beforeQueue={flush} onSubmit={handleSearchSubmit} />}
      {prompt?.kind === "add" && settings && <AddLinks close={dismiss} onSuccess={submission} beforeQueue={flush}
        initialQuality={settings.quality} allowFallback={settings.allowFallback} previewOnly={account?.accessMode === "preview"} tokenForm={isMac && account?.accessMode === "unknown"} mode={`${effectiveMode}:${effectiveTheme}`} />}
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
      {!wizardOpen && !folderFlow && (prompt?.kind === "setup" || (isMac && prompt?.kind === "confirm" && prompt.restore?.kind === "setup")) && <AccountSetupDialog finish={input => void validate(input, "setup")}
        signIn={() => void validate(undefined, "setup", "email")} cancel={() => void cancelValidation()}
        close={() => { void cancelValidation(); dismiss(); }}
        busy={validation?.origin === "setup"} validating={validation?.origin === "setup" && validation.processing}
        signingIn={validation?.origin === "setup" && validation.method === "email"}
        authPhase={validation?.origin === "setup" ? authPhase : null}
        reason={account?.reason} message={accountMessage} errorCode={accountErrorCode ?? account?.reasonCode} hasSavedToken={account?.hasToken}
        retryKeyring={canRetryKeyring(account?.reasonCode) ? retryKeyringAccess : undefined}
        focusHosted={() => void focusSignInWindow()} />}
      {prompt?.kind === "confirm" && (
        <Confirmation key={prompt.title} title={prompt.title} description={prompt.description} label={prompt.label}
          cancelLabel={prompt.cancelLabel} destructive={prompt.destructive}
          validateAccount={prompt.accountValidation}
          confirm={async () => { await prompt.action(); if (!prompt.accountValidation) dismiss(); }}
          close={async () => { await prompt.decline?.(); setPrompt(prompt.restore ?? null); }} />
      )}
      {!prompt && !searchOpen && !wizardOpen && !folderFlow && !lyricsTarget && plan && (
        <Confirmation key={`${plan.id}:${plan.planRevision}`} title={`Download ${plan.trackCount} ${plan.unit === "pdfs" ? "booklets" : "tracks"}?`}
          description="Transfers will wait for your confirmation."
          label="Start downloads" confirm={() => decide(plan, true)} close={() => decide(plan, false)} />
      )}
      <LyricsModal
        target={lyricsTarget}
        onClose={() => setLyricsTarget(null)}
        activeTrack={activeTrack}
        durationMs={player.snapshot.durationMs}
        onSeek={ms => void player.seek(ms)}
      />
  </>;
}
