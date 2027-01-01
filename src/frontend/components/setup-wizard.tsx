import { ArrowLeft, ArrowRight } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { desktop, errorMessage, type Account, type Bootstrap, type DataFolderInfo } from "@/lib/desktop";
import { AccountConnectForm, emptyAccountDraft, type AccountConnectFormProps, type AccountDraft } from "./account-connect-form";
import { FolderFields, useFolderChoice } from "./data-folder-dialog";
import { Modal } from "./ui/modal";
import { SuoneloLogo } from "./SuoneloLogo";
import { Button } from "./ui/primitives";
import { Step, Stepper } from "./ui/stepper";

const titles = ["Welcome to suonelo", "Choose where suonelo stores its data", "Connect to Qobuz"] as const;

const stepperTheme = {
  "--stepper-ink": "var(--ink)",
  "--stepper-muted": "var(--dim)",
  "--stepper-faint": "var(--line)",
  "--stepper-well": "var(--bg)",
  "--stepper-tile": "var(--hover)",
  "--stepper-tile-edge": "var(--line)",
  "--stepper-tile-highlight": "transparent",
  "--stepper-tile-shadow": "none",
  "--stepper-solid": "var(--accent)",
  "--stepper-solid-ink": "var(--on, var(--ink))",
} as CSSProperties;

export function SetupWizard({ folder, save, close, account, accountState }: {
  folder: DataFolderInfo;
  save: (bootstrap: Bootstrap) => void;
  close: () => void;
  account: Omit<AccountConnectFormProps, "draft" | "setDraft" | "initialFocus">;
  accountState?: Account["state"];
}) {
  const [step, setStep] = useState(1);
  const [draft, setDraft] = useState<AccountDraft>(emptyAccountDraft);
  const [savingFolder, setSavingFolder] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const selection = useFolderChoice(folder);
  const busy = account.busy || savingFolder;

  useEffect(() => {
    if (accountState === "ready") close();
  }, [accountState, close]);

  async function go(next: number) {
    if (busy || next === step) return;
    if (next === 3) {
      const selected = selection.commit();
      if (!selected) {
        const focusPath = () => dialog.current?.querySelector<HTMLInputElement>(".stepper__pane:not([inert]) .field input")?.focus();
        if (step === 2) focusPath();
        else { setStep(2); requestAnimationFrame(focusPath); }
        return;
      }
      const unchanged = folder.status === "ready"
        && selected.mode === folder.mode
        && (selected.mode !== "custom" || selected.customPath === folder.path);
      if (!unchanged) {
        setSavingFolder(true);
        try {
          const boot = folder.status === "ready"
            ? await desktop.relocateDataFolder(selected.mode, selected.customPath)
            : await desktop.selectInitialDataFolder(selected.mode, selected.customPath);
          save(boot);
        } catch (failure) {
          selection.setError(errorMessage(failure));
          return;
        } finally {
          setSavingFolder(false);
        }
      }
    }
    setStep(next);
  }

  useLayoutEffect(() => {
    if (step === 1 && !dialog.current?.open) return;
    dialog.current?.querySelector<HTMLElement>(".stepper__pane:not([inert]) [data-step-heading]")?.focus({ preventScroll: true });
  }, [step]);

  return (
    <Modal title={titles[step - 1]} dialogRef={dialog} className="setup-frame setup-wizard" busy={busy}
      cancel={() => {
        if (savingFolder) return;
        if (account.busy) account.cancel();
        else if (step === 3) close();
        else if (step > 1) void go(step - 1);
      }}
      heading={id => {
        const heading = (number: number) => (
          <h2 id={step === number ? id : undefined} data-step-heading tabIndex={-1}>{titles[number - 1]}</h2>
        );
        return (
          <Stepper className="setup-stepper" width="100%" step={step} onStepChange={next => void go(next)}
            linear disableStepIndicators={busy} style={stepperTheme} aria-label="Setup progress">
            <Step title="Welcome">
              <section className="setup-page setup-welcome">
                <div className="setup-welcome-copy">
                  <SuoneloLogo />
                  {heading(1)}
                  <p>Browse Qobuz, save bookmarks, and download music to your computer.</p>
                  <p className="dim">Choose where to keep your settings, then connect your Qobuz account.</p>
                </div>
                <div className="actions setup-step-actions">
                  <Button className="primary with-icon" data-initial-focus onClick={() => void go(2)}>
                    Get started <ArrowRight className="icon" aria-hidden />
                  </Button>
                </div>
              </section>
            </Step>
            <Step title="Data folder">
              <section className="setup-page setup-folder-page">
                <div className="setup-page-body">
                  {heading(2)}
                  <p className="dim">Your data folder holds settings, bookmarks, and recent searches.</p>
                  <FolderFields {...selection} disabled={savingFolder} />
                </div>
                <div className="actions setup-step-actions">
                  <Button className="ghost with-icon" disabled={savingFolder} onClick={() => void go(1)}>
                    <ArrowLeft className="icon" aria-hidden />Back
                  </Button>
                  <Button className="primary" disabled={savingFolder} onClick={() => void go(3)}>
                    {savingFolder ? "Saving…" : "Continue to account setup"}
                  </Button>
                </div>
              </section>
            </Step>
            <Step title="Qobuz account">
              <section className="setup-page setup-account-page">
                <div className="setup-page-body">
                  {heading(3)}
                  <p className="dim">Sign in to browse Qobuz and add music to Downloads.</p>
                  <AccountConnectForm {...account} accountState={accountState} draft={draft} setDraft={setDraft} />
                </div>
                <div className="actions setup-step-actions">
                  <Button className="ghost with-icon" disabled={busy} onClick={() => void go(2)}>
                    <ArrowLeft className="icon" aria-hidden />Back
                  </Button>
                  <Button className="ghost" disabled={busy} onClick={close}>Skip</Button>
                </div>
              </section>
            </Step>
          </Stepper>
        );
      }}>
      {null}
    </Modal>
  );
}
