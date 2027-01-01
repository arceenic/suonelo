import { CircleCheck, Monitor, Moon, Sun, UserRound } from "lucide-react";
import dynamic from "next/dynamic";
import { memo, useId, useState, type ReactNode } from "react";
import { accountLabels } from "@/lib/app-types";
import { animateAppearance } from "@/lib/appearance";
import type {
  Account, AuthPhase, Credentials, MetadataField, Mode, Settings, SettingsPatch, Theme,
} from "@/lib/desktop";
import { About } from "./about";
import { AccountConnectForm } from "./account-connect-form";
import { ArtworkMetadataSettings } from "./artwork-metadata-settings";
import { ConnectionSlider } from "./connection-controls";
import { PrivacyPolicy } from "./privacy-policy";
import type { Notify } from "./toast";
import { AnimatedSelect } from "./ui/animated-select";
import { MovingChoices } from "./ui/moving-choices";
import { Button, Field, SettingSwitch } from "./ui/primitives";

const OutputSettings = dynamic(() => import("./output-settings").then(m => m.OutputSettings), { ssr: false });
const preloadOutputSettings = () => { void import("./output-settings"); };

const sections = ["General", "Account", "Download", "Output", "Artwork & Metadata", "Appearance", "About", "Privacy", "Debug"] as const;
export type Section = typeof sections[number];
type Edit = (changes: SettingsPatch) => void;

const descriptions: Partial<Record<Section, string>> = {
  Download: "Choose the audio format and how quickly links start.",
  Output: "Click a badge to insert it into the focused field, or drag it into either template.",
  Appearance: "Follow the system appearance or choose a mode and theme.",
  Debug: "Record diagnostic activity locally in your data folder and export readable reports for troubleshooting.",
};

const qualityOptions = [
  "1 · MP3 · 320 kbps", "2 · FLAC · 16-bit / 44.1 kHz",
  "3 · FLAC · up to 24-bit / 96 kHz", "4 · FLAC · up to 24-bit / 192 kHz",
].map((label, index) => ({ value: index + 1, label }));
const lyricsOptions = [
  { value: "off", label: "Do not save" }, { value: "embed", label: "Embed in file" },
  { value: "external", label: "Save as external file" },
] as const;

const themes: Record<Theme, string> = {
  Suonelo: "suonelo",
  Vercel: "I don't like colors", Spotify: "Avocado",
  "Material Design": "Prune", Claymorphism: "Papaya", Violet: "Ube",
};

const themeEntries = Object.entries(themes) as [Theme, string][];

const modes = [
  { id: "system", label: "Match system", Icon: Monitor },
  { id: "light", label: "Light", Icon: Sun },
  { id: "dark", label: "Dark", Icon: Moon },
] satisfies { id: Mode; label: string; Icon: typeof Monitor }[];

function DownloadSettings({ settings, patch, pending, apply, modePending }: {
  settings: Settings; patch: Edit; pending: boolean; apply: () => void; modePending: boolean;
}) {
  const [interval, setIntervalValue] = useState(String(settings.intervalSeconds));
  const sequential = settings.downloadMode === "sequential";
  return (
    <>
      <AnimatedSelect label="Requested quality" value={settings.quality} items={qualityOptions} change={quality => patch({ quality })} />
      <Field label="Interval between link starts (seconds)">
        <input type="number" min={0} step={1} value={interval} onChange={event => {
          const value = event.currentTarget.valueAsNumber;
          setIntervalValue(event.currentTarget.value);
          if (Number.isSafeInteger(value) && value >= 0) patch({ intervalSeconds: value });
        }} />
      </Field>
      <p className="field-title" id="download-mode">Download mode</p>
      <MovingChoices className="mode-picker download-mode" role="group" aria-labelledby="download-mode" value={settings.downloadMode}>
        <Button data-choice="sequential" aria-pressed={sequential} onClick={() => patch({ downloadMode: "sequential" })}>Sequential</Button>
        <Button data-choice="concurrent" aria-pressed={!sequential} onClick={() => patch({ downloadMode: "concurrent" })}>Concurrent</Button>
      </MovingChoices>
      {modePending && <p className="notice" role="status">Download mode change pending until active jobs finish.</p>}
      <ConnectionSlider label={sequential ? "Max connections" : "Max connections per job"} value={settings.maxConnections}
        change={maxConnections => patch({ maxConnections })} />
      <p>{sequential
        ? "One job at a time. Auto allows four transfers and Unlimited allows up to 32, subject to recovery safeguards."
        : "Multiple jobs share eight transfers. Auto allows four per job and Unlimited uses the shared ceiling."}</p>
      <AnimatedSelect label="Lyrics" value={settings.lyricsMode} items={lyricsOptions} change={lyricsMode => patch({ lyricsMode })} />
      <p>Qobuz lyrics are unavailable. Enabled lyrics modes use LRCLIB.</p>
      <SettingSwitch name="albumsOnly" label="Limited to album releases" checked={settings.limitedToAlbumReleases}
        description="Skip singles, EPs, and Various Artists compilations when processing releases."
        change={limitedToAlbumReleases => patch({ limitedToAlbumReleases })} />
      <SettingSwitch name="allowFallback" label="Allow fallback" checked={settings.allowFallback}
        description="Use a lower FLAC quality down to CD quality. When off, skip tracks unavailable at the requested quality."
        change={allowFallback => patch({ allowFallback })} />
      <SettingSwitch name="bookletOnly" label="Booklet only" checked={settings.bookletOnly}
        description="Save available PDF booklets without downloading audio, artwork, or lyrics."
        change={bookletOnly => patch({ bookletOnly })} />
      <Button data-action="apply-queued" disabled={!pending} onClick={apply}>Apply to queued jobs</Button>
    </>
  );
}

function AccountSettings({ account, ...actions }: AccountActions & { account: Account }) {
  const [switchingAccount, setSwitchingAccount] = useState<Account | null>(null);
  const formId = useId();
  const connected = account.state === "ready";
  const open = switchingAccount === account;
  const Icon = connected ? CircleCheck : UserRound;
  const tier = account.tierLabel ?? (account.accessMode === "preview" ? "MP3 previews" : "Studio");
  const method = account.authMethod === "email" ? "Email sign-in" : account.authMethod === "token" ? "Token sign-in" : null;
  const stateHeading = account.state === "missing" ? "Qobuz account" : accountLabels[account.state];
  const details = [account.maskedHint, tier, method].filter(Boolean).join(" · ");

  return (
    <div className="preview-account-settings">
      <div className="account-summary">
        <div className="account-summary-main">
          <span className="account-summary-mark" data-connected={connected || undefined}><Icon className="icon" aria-hidden /></span>
          <div>
            <h3>{connected ? "Connected to Qobuz" : stateHeading}</h3>
            <p className="dim">{connected ? details : "Connect to search the catalog and add music to Downloads."}</p>
          </div>
        </div>
        {connected && (
          <Button aria-expanded={open} aria-controls={formId} disabled={actions.busy}
            onClick={() => { setSwitchingAccount(open ? null : account); actions.clearMessage(); }}>
            {open ? "Cancel switch" : "Switch account"}
          </Button>
        )}
      </div>
      <div id={formId} hidden={connected && !open} className="account-settings-form">
        {(!connected || open) && (
          <>
            {connected && (
              <p className="dim account-switch-note">
                Switching accounts clears the Downloads queue after you confirm. Saved files, bookmarks, and search history stay with this profile.
              </p>
            )}
            <AccountConnectForm key={actions.commitRevision} {...actions} reason={account.reason}
              accountState={account.state} hasSavedToken={account.hasToken} hasAppId={account.hasAppId}
              hasSecret={account.hasSecret} hasRememberedAppPair={account.hasRememberedAppPair}
              canRememberSavedAppPair={account.canRememberSavedAppPair} allowSavedSubmit
              finish={input => void actions.validate(input)} />
          </>
        )}
      </div>
      {(account.hasSavedCredentials ?? account.hasToken) && (
        <div className="account-sign-out">
          <p className="dim">Sign out to remove your saved Qobuz sign-in details from this computer.</p>
          <Button className="danger" disabled={actions.busy} onClick={actions.remove}>Sign out</Button>
        </div>
      )}
    </div>
  );
}

interface AccountActions {
  validate: (input?: Credentials) => Promise<boolean>;
  signIn: () => void;
  remove: () => void;
  cancel: () => void;
  clearMessage: () => void;
  retryKeyring?: () => void;
  focusHosted?: () => void;
  busy: boolean;
  validating: boolean;
  signingIn?: boolean;
  authPhase?: AuthPhase | null;
  message: string;
  errorCode?: string | null;
  commitRevision: number;
}

export const SettingsPage = memo(function SettingsPage({
  section, select, settings, patch, theme, retryTheme, metadata, account, accountActions, pending, apply, notify, modePending, general, debug,
}: {
  section: Section; select: (section: Section) => void; settings: Settings; patch: Edit; theme: Theme; retryTheme?: () => void;
  metadata: MetadataField[]; account: Account;
  accountActions: AccountActions; pending: boolean; apply: () => void; notify: Notify; modePending: boolean;
  general?: ReactNode;
  debug?: ReactNode;
}) {
  return (
    <div className="settings">
      <nav aria-label="Settings sections">
        {sections.map(name => (
          <Button key={name} aria-current={section === name}
            onMouseEnter={name === "Output" ? preloadOutputSettings : undefined}
            onFocus={name === "Output" ? preloadOutputSettings : undefined}
            onClick={() => select(name)}>
            {name}
          </Button>
        ))}
      </nav>
      <section key={section} data-motion-surface className={section === "Privacy" ? "config panel privacy-panel" : "config panel"} aria-labelledby="section-title">
        <h2 id="section-title">{section === "Privacy" ? "Privacy Policy" : section}</h2>
        {section === "General" && general}
        {section === "Privacy" && <PrivacyPolicy notify={notify} />}
        {descriptions[section] && <p>{descriptions[section]}</p>}
        {section === "Download" && <DownloadSettings settings={settings} patch={patch} pending={pending} apply={apply} modePending={modePending} />}
        {section === "Output" && <OutputSettings settings={settings} patch={patch} notify={notify} />}
        {section === "Artwork & Metadata" && (
          <ArtworkMetadataSettings settings={settings} patch={patch} metadata={metadata} />
        )}
        {section === "Account" && <AccountSettings account={account} {...accountActions} />}
        {section === "Appearance" && (
          <>
            <p className="field-title" id="color-mode">Color mode</p>
            <MovingChoices className="mode-picker" role="group" aria-labelledby="color-mode" value={settings.appearance}>
              {modes.map(({ id, label, Icon }) => (
                <Button key={id} data-choice={id} aria-pressed={settings.appearance === id} onClick={() => animateAppearance(() => patch({ appearance: id }))}>
                  <Icon className="icon" aria-hidden /> {label}
                </Button>
              ))}
            </MovingChoices>
            <p className="field-title" id="theme-list">Themes</p>
            <div className="themes" role="group" aria-labelledby="theme-list">
              {themeEntries.map(([id, label]) => (
                <Button key={id} className="theme" aria-pressed={theme === id}
                  onClick={() => animateAppearance(() => patch({ theme: id }))}>
                  <span className="swatch" data-theme={id} aria-hidden />{label}
                </Button>
              ))}
            </div>
            {retryTheme && <Button onClick={retryTheme}>Retry saving theme</Button>}
          </>
        )}
        {section === "About" && <About notify={notify} />}
        {section === "Debug" && debug}
      </section>
    </div>
  );
});
