import { CircleCheck, Monitor, Moon, Sun, UserRound } from "lucide-react";
import { useId, useState, type ReactNode } from "react";
import {
  type Account, type AuthPhase, type Credentials, type MetadataField, type Mode,
  type Settings, type SettingsPatch, type Theme,
} from "@/lib/desktop";
import { OutputSettings } from "./output-settings";
import type { Notify } from "./toast";
import { Button, Field, SettingSwitch } from "./ui/primitives";
import { AnimatedSelect } from "./ui/animated-select";
import { MovingChoices } from "./ui/moving-choices";
import { ConnectionSlider } from "./connection-controls";
import { AccountConnectForm } from "./account-connect-form";
import { About } from "./about";
import { PrivacyPolicy } from "./privacy-policy";
import { AdvancedMetadata } from "./advanced-metadata";
import { animateAppearance } from "@/lib/appearance";

const sections = ["General", "Account", "Download", "Output", "Artwork & Metadata", "Appearance", "About", "Privacy"] as const;
export type Section = typeof sections[number];
type Edit = (changes: SettingsPatch) => void;

const descriptions: Partial<Record<Section, string>> = {
  Download: "Choose the audio format and how quickly links start.",
  Output: "Click a badge to insert it into the focused field, or drag it into either template.",
  Appearance: "Follow the system appearance or choose a mode and theme.",
};

const qualityOptions = [
  "1 · MP3 · 320 kbps", "2 · FLAC · 16-bit / 44.1 kHz",
  "3 · FLAC · up to 24-bit / 96 kHz", "4 · FLAC · up to 24-bit / 192 kHz",
].map((label, index) => ({ value: index + 1, label }));
const lyricsOptions = [
  { value: "off", label: "Do not save" }, { value: "embed", label: "Embed in file" },
  { value: "external", label: "Save as external file" },
] as const;
const artworkOptions = [
  { value: "original", label: "Original" }, { value: "1200", label: "1200 px" },
  { value: "600", label: "600 px" }, { value: "300", label: "300 px" },
] as const;

const themes: Record<Theme, string> = {
  Suonelo: "suonelo",
  Vercel: "I don't like colors", Spotify: "Avocado",
  "Material Design": "Prune", Claymorphism: "Papaya", Violet: "Ube",
};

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

function invalidCoverFilename(text: string) {
  const value = text.trim();
  return new TextEncoder().encode(value).length > 220 || /[<>:"/\\|?*\u0000-\u001f\u007f-\u009f]/.test(value) || value.endsWith(".")
    || /^(con|prn|aux|nul|conin\$|conout\$|com[1-9¹²³]|lpt[1-9¹²³]) *(\.|$)/i.test(value)
    || /\.(avif|bmp|gif|heic|heif|ico|jpe?g|png|svg|tiff?|webp)$/i.test(value);
}

function ArtworkMetadata({ settings, patch, metadata }: { settings: Settings; patch: Edit; metadata: MetadataField[] }) {
  const [filename, setFilename] = useState(settings.coverFilename);
  const invalid = invalidCoverFilename(filename);
  const eligible = metadata.filter(field => field.eligible !== false);
  const raw = eligible.filter(field => field.rawPath || /^(album|track)\//.test(field.id));
  const rawIds = new Set(raw.map(field => field.id));
  const standard = eligible.filter(field => !rawIds.has(field.id));
  return (
    <>
      <section className="settings-group" aria-labelledby="artwork-heading">
        <h3 id="artwork-heading">Artwork</h3>
        <p>Save the best available cover up to the chosen size beside the audio.</p>
        <SettingSwitch name="downloadCover" label="Download cover art" checked={settings.downloadCoverArt}
          description="Save a separate image beside the audio and enable artwork options."
          change={downloadCoverArt => {
            if (!downloadCoverArt && invalid) setFilename(settings.coverFilename);
            patch({ downloadCoverArt });
          }} />
        <fieldset className="artwork-options" aria-label="Artwork options" disabled={!settings.downloadCoverArt}>
          <SettingSwitch name="embedArt" label="Embed cover art" checked={settings.embedCoverArt}
            description="Put the cover image inside each downloaded audio file."
            change={embedCoverArt => patch({ embedCoverArt })} />
          <AnimatedSelect label="Artwork resolution" value={settings.artwork} items={artworkOptions}
            disabled={!settings.downloadCoverArt} change={artwork => patch({ artwork })} />
          <Field label="Cover art filename">
            <input value={filename} placeholder="cover" aria-invalid={invalid}
              aria-describedby="cover-name-help cover-name-error" onChange={event => {
                const value = event.target.value;
                setFilename(value);
                if (!invalidCoverFilename(value)) patch({ coverFilename: value.trim() });
              }} />
            <small id="cover-name-help">Enter a name without an extension. Leave it blank to use cover.</small>
            <span id="cover-name-error" className="field-error" aria-live="polite">
              {invalid ? "Use a valid filename without an image extension." : ""}
            </span>
          </Field>
        </fieldset>
      </section>
      <section className="settings-group" aria-labelledby="metadata-heading">
        <h3 id="metadata-heading">Metadata</h3>
        <p>Disabled fields leave source tags intact. Additional fields are opt-in.</p>
        <div className="meta-grid">
          {standard.map(field => (
            <label key={field.id} className="check" title={field.description}>
              <input type="checkbox" checked={settings.tags[field.id] ?? field.defaultEnabled}
                onChange={event => patch({ tags: { ...settings.tags, [field.id]: event.target.checked } })} />
              {field.label}
            </label>
          ))}
          {!metadata.length && <span className="dim">The metadata catalog is unavailable.</span>}
        </div>
        <AdvancedMetadata fields={raw} settings={settings} patch={patch} />
      </section>
    </>
  );
}

export const accountLabels: Record<Account["state"], string> = {
  missing: "Credentials are missing",
  validating: "Validating credentials",
  unvalidated: "Credentials need validation",
  ready: "Signed in",
  rejected: "Qobuz rejected the saved token",
};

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

export function SettingsPage({
  section, select, settings, patch, theme, retryTheme, metadata, account, accountActions, pending, apply, notify, modePending, general,
}: {
  section: Section; select: (section: Section) => void; settings: Settings; patch: Edit; theme: Theme; retryTheme?: () => void;
  metadata: MetadataField[]; account: Account;
  accountActions: AccountActions; pending: boolean; apply: () => void; notify: Notify; modePending: boolean;
  general?: ReactNode;
}) {
  return (
    <div className="settings">
      <nav aria-label="Settings sections">
        {sections.map(name => <Button key={name} aria-current={section === name} onClick={() => select(name)}>{name}</Button>)}
      </nav>
      <section key={section} data-motion-surface className={section === "Privacy" ? "config panel privacy-panel" : "config panel"} aria-labelledby="section-title">
        <h2 id="section-title">{section === "Privacy" ? "Privacy Policy" : section}</h2>
        {section === "General" && general}
        {section === "Privacy" && <PrivacyPolicy notify={notify} />}
        {descriptions[section] && <p>{descriptions[section]}</p>}
        {section === "Download" && <DownloadSettings settings={settings} patch={patch} pending={pending} apply={apply} modePending={modePending} />}
        {section === "Output" && <OutputSettings settings={settings} patch={patch} notify={notify} />}
        {section === "Artwork & Metadata" && (
          <>
            <ArtworkMetadata settings={settings} patch={patch} metadata={metadata} />
            <p className="dim">When artwork is too large for a FLAC file, suonelo fits a smaller copy inside it. The separate cover image keeps its selected size.</p>
          </>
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
              {(Object.entries(themes) as [Theme, string][]).map(([id, label]) => (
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
      </section>
    </div>
  );
}
