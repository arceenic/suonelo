import { Tooltip } from "@base-ui/react/tooltip";
import { readText } from "@tauri-apps/plugin-clipboard-manager";
import { Clipboard, Eye, EyeOff } from "lucide-react";
import { useId, useRef, useState, type Dispatch, type FormEvent, type SetStateAction } from "react";
import { automaticSetupFailure, desktop, type Account, type AuthPhase, type Credentials } from "@/lib/desktop";
import { automaticSetupRetry, isMac } from "@/lib/platform";
import { Modal } from "./ui/modal";
import { Button, ValidationButton } from "./ui/primitives";

const TOKEN_PATTERN = /["'](?:user_auth_token|token)["']\s*:\s*["']([^"']+)["']|[?&]user_auth_token=([^&#\s"']+)|x-user-auth-token:\s*([^\s"';]+)/i;

export interface AccountDraft {
  token: string;
  appId: string;
  secret: string;
  manual: boolean;
  extracted: boolean;
}

export const emptyAccountDraft: AccountDraft = {
  token: "", appId: "", secret: "", manual: false, extracted: false,
};

function extractToken(text: string): { value: string; extracted: boolean } {
  const trimmed = text.trim();
  const found = TOKEN_PATTERN.exec(trimmed);
  const token = found && (found[1] ?? found[2] ?? found[3]);
  if (!token) return { value: trimmed, extracted: false };
  try { return { value: decodeURIComponent(token), extracted: true }; }
  catch { return { value: token, extracted: true }; }
}

function SecretField({ label, value, change, disabled, initialFocus, placeholder, paste }: {
  label: string; value: string; change: (value: string) => void; disabled: boolean;
  initialFocus?: boolean; placeholder?: string; paste?: boolean | ((text: string) => void);
}) {
  const id = useId();
  const [visible, setVisible] = useState(false);
  const Icon = visible ? EyeOff : Eye;
  const applyPaste = typeof paste === "function" ? paste : change;
  return (
    <div className={`field setup-password${paste ? " preview-paste-field" : ""}`}>
      <label htmlFor={id}>{label}</label>
      <input id={id} data-initial-focus={initialFocus} type={visible ? "text" : "password"}
        autoComplete="off" spellCheck={false} disabled={disabled} value={value} placeholder={placeholder}
        onChange={event => change(event.target.value)}
        onPaste={event => {
          if (!paste) return;
          event.preventDefault();
          applyPaste(event.clipboardData.getData("text"));
        }} />
      {paste && (
        <Button className="ghost setup-password-eye preview-paste-icon" disabled={disabled}
          aria-label={`Paste ${label} from clipboard`} title="Paste from clipboard"
          onClick={() => void readText().then(applyPaste).catch(() => document.getElementById(id)?.focus())}>
          <Clipboard className="icon" aria-hidden />
        </Button>
      )}
      <Button type="button" className="ghost setup-password-eye" disabled={disabled}
        aria-label={`${visible ? "Hide" : "Show"} ${label}`}
        onClick={() => setVisible(current => !current)}>
        <Icon className="icon" aria-hidden />
      </Button>
    </div>
  );
}

export interface AccountConnectFormProps {
  finish: (input?: Credentials) => void;
  signIn: () => void;
  cancel: () => void;
  reason?: string | null;
  busy: boolean;
  validating: boolean;
  signingIn?: boolean;
  authPhase?: AuthPhase | null;
  message: string;
  errorCode?: string | null;
  accountState?: Account["state"];
  hasSavedToken?: boolean;
  hasAppId?: boolean;
  hasSecret?: boolean;
  hasRememberedAppPair?: boolean;
  canRememberSavedAppPair?: boolean;
  allowSavedSubmit?: boolean;
  retryKeyring?: () => void;
  focusHosted?: () => void;
  initialFocus?: boolean;
  draft?: AccountDraft;
  setDraft?: Dispatch<SetStateAction<AccountDraft>>;
}

export function AccountConnectForm({
  finish, signIn, cancel, reason, busy, validating, signingIn, authPhase, message, errorCode,
  accountState, hasSavedToken, hasAppId, hasSecret, hasRememberedAppPair, canRememberSavedAppPair,
  allowSavedSubmit = false, retryKeyring, focusHosted, initialFocus, draft, setDraft,
}: AccountConnectFormProps) {
  const [local, setLocal] = useState<AccountDraft>(emptyAccountDraft);
  const { token, appId, secret, manual, extracted } = draft ?? local;
  const changeDraft = (patch: Partial<AccountDraft>) => (setDraft ?? setLocal)(current => ({ ...current, ...patch }));
  const pair = useId();
  const tooltipHost = useRef<HTMLSpanElement>(null);
  const enteredId = manual ? appId.trim() : "";
  const enteredSecret = manual ? secret.trim() : "";
  const entered = Boolean(token.trim() || enteredId || enteredSecret);
  const canRetry = automaticSetupFailure(errorCode) && (Boolean(token.trim()) || Boolean(hasSavedToken));
  const appPairComplete = Boolean(enteredId) === Boolean(enteredSecret);
  const canReuseSaved = allowSavedSubmit && !entered && (Boolean(hasSavedToken) || accountState === "unvalidated")
    && accountState !== "rejected" && accountState !== "ready";
  const canSubmit = appPairComplete && (Boolean(token.trim()) || canReuseSaved);
  const showFocusWindow = Boolean(signingIn && (authPhase === "waiting_for_browser" || (authPhase === undefined && focusHosted)));
  const statusText = message || reason || "";

  function pasteToken(text: string) {
    const parsed = extractToken(text);
    changeDraft({ token: parsed.value, extracted: parsed.extracted });
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSubmit || busy) return;
    finish(entered ? { token: extractToken(token).value, appId: enteredId, secret: enteredSecret } : undefined);
  }

  return (
    <form className="preview-account-form" onSubmit={submit}>
      <div className="account-connect-fields">
        <SecretField label="Qobuz token" value={token} change={value => changeDraft({ token: value, extracted: false })}
          paste={pasteToken} disabled={busy} initialFocus={initialFocus} placeholder={hasSavedToken ? "••••••••" : "Enter your token"} />
        {extracted && <p role="status" className="dim">Token found in pasted text.</p>}
        <div className="account-custom-credentials">
          <label className="switch-row account-custom-switch">
            <span className="switch-copy"><span>Use custom App ID and App Secret</span></span>
            <span className="switch-control">
              <input type="checkbox" role="switch" data-setting="customAppCredentials" checked={manual}
                disabled={busy} aria-controls={pair} aria-label="Use custom App ID and App Secret"
                onChange={event => changeDraft({ manual: event.target.checked })} />
              <span className="switch-track" aria-hidden />
            </span>
          </label>
          <div className="app-credentials" id={pair} data-expanded={manual} inert={!manual} aria-hidden={!manual || undefined}>
            <div className="account-advanced-fields">
              <div className="field setup-password">
                <label htmlFor={`${pair}-app`}>App ID</label>
                <input id={`${pair}-app`} autoComplete="off" disabled={busy} value={appId}
                  placeholder={hasAppId ? "Saved" : "Enter App ID"} onChange={event => changeDraft({ appId: event.target.value })} />
                <Button className="ghost setup-password-eye" aria-label="Paste App ID from clipboard" title="Paste from clipboard"
                  disabled={busy} onClick={() => void readText().then(value => changeDraft({ appId: value })).catch(() => document.getElementById(`${pair}-app`)?.focus())}>
                  <Clipboard className="icon" aria-hidden />
                </Button>
              </div>
              <SecretField label="App Secret" value={secret} change={value => changeDraft({ secret: value })}
                paste={value => changeDraft({ secret: value })} disabled={busy} placeholder={hasSecret ? "••••••••" : "Enter App Secret"} />
              {isMac && <p className="dim">suonelo saves a validated manual pair for future token sign-ins on this profile.</p>}
            </div>
          </div>
        </div>
        {isMac && hasRememberedAppPair && <p className="dim">Saved app credentials are available if Qobuz rejects the Web Player App ID.</p>}
        {!appPairComplete && <p className="notice error" role="status">Enter both App ID and App Secret, or leave both empty.</p>}
        {statusText && <p className={`notice${errorCode && !busy ? " error" : ""}`} role="status">{statusText}</p>}
      </div>
      <div className="actions preview-connect-actions">
        {busy ? (
          <>
            {validating && <ValidationButton className="primary" label="Connect" validating disabled />}
            {showFocusWindow && (
              <Button onClick={() => void (focusHosted ? focusHosted() : desktop.focusEmailSignIn().catch(() => undefined))}>
                Focus sign-in window
              </Button>
            )}
            <Button onClick={cancel}>Cancel sign-in</Button>
          </>
        ) : (
          <>
            <ValidationButton type="submit" className="primary" label="Connect" validating={validating} disabled={!canSubmit} />
            <span ref={tooltipHost}>
              <Tooltip.Provider>
                <Tooltip.Root>
                  <Tooltip.Trigger render={<Button className="ghost" onClick={signIn} />}>Sign in with email</Tooltip.Trigger>
                  <Tooltip.Portal container={tooltipHost}>
                    <Tooltip.Positioner side="bottom" sideOffset={7}>
                      <Tooltip.Popup className="preview-credential-tooltip">
                        Enter your email and password in the Qobuz sign-in window.
                      </Tooltip.Popup>
                    </Tooltip.Positioner>
                  </Tooltip.Portal>
                </Tooltip.Root>
              </Tooltip.Provider>
            </span>
            {retryKeyring && <Button onClick={retryKeyring}>Retry keyring access</Button>}
            {isMac && !entered && canRememberSavedAppPair && (
              <Button onClick={() => finish({ token: "", rememberSavedAppPair: true })}>Remember saved app credentials</Button>
            )}
            {canRetry && (
              <Button onClick={() => finish(automaticSetupRetry(extractToken(token).value))}>Retry automatic setup</Button>
            )}
          </>
        )}
      </div>
    </form>
  );
}

export function AccountSetupDialog({ close, ...props }: Omit<AccountConnectFormProps, "initialFocus"> & {
  close: () => void;
}) {
  return (
    <Modal
      className="setup-frame account-setup-dialog"
      title="Connect to Qobuz"
      description="Connect your Qobuz account to browse the catalog and add music to Downloads."
      cancel={props.busy ? props.cancel : close}
      heading={id => (
        <div className="preview-dialog-head">
          <h2 id={id}>Connect to Qobuz</h2>
          {!props.busy && <Button className="ghost" onClick={close}>Skip</Button>}
        </div>
      )}
    >
      <AccountConnectForm {...props} initialFocus />
    </Modal>
  );
}
