import { AlertCircle, Check, Download, RotateCw, Trash2 } from "lucide-react";
import { useEffect, useId } from "react";
import type { DebugLogStatusDto, DebugLogVerbosity, Settings, SettingsPatch } from "@/lib/desktop";
import { MovingChoices } from "./ui/moving-choices";
import { Button, SettingSwitch } from "./ui/primitives";

const verbosityOptions: { value: DebugLogVerbosity; label: string; help: string }[] = [
  {
    value: "minimal",
    label: "Minimal",
    help: "Login outcomes, searches, Qobuz API attempts and retries, playback starts and stops, setting changes, and warnings or errors.",
  },
  {
    value: "standard",
    label: "Standard",
    help: "Compact API summaries, download lifecycle events, lyrics lookup outcomes, buffer underruns, and output disconnect recovery details.",
  },
  {
    value: "verbose",
    label: "Verbose",
    help: "Full sanitized Qobuz API responses including background Explore prefetches, auth transitions, and negotiated audio output parameters.",
  },
];

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1).replace(/\.0$/, "")} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1).replace(/\.0$/, "")} MB`;
}

export function DebugSettings({
  settings,
  patch,
  flush,
  status,
  onRefreshStatus,
  onOpenExport,
  onRequestClear,
}: {
  settings: Settings;
  patch: (changes: SettingsPatch) => void;
  flush: () => Promise<void>;
  status: DebugLogStatusDto | null;
  onRefreshStatus: () => void;
  onOpenExport: () => void;
  onRequestClear: () => void;
}) {
  const verbosityLabelId = useId();
  const activeIndex = Math.max(0, verbosityOptions.findIndex(opt => opt.value === settings.debugLoggingVerbosity));
  const hasEntries = Boolean(status?.hasEntries);
  const liveState = status?.lastWriteError ? "error" : settings.debugLoggingEnabled ? "recording" : "off";
  const liveLabel = liveState === "error" ? "Write error" : liveState === "recording" ? "Recording" : "Off";

  useEffect(() => {
    onRefreshStatus();
  }, [settings.debugLoggingEnabled, settings.debugLoggingVerbosity, onRefreshStatus]);

  return (
    <div className="debug-settings">
      <div className="debug-ledger">
        <div className="debug-ledger-head">
          <SettingSwitch
            name="debugLoggingEnabled"
            label="Enable debug logging"
            checked={settings.debugLoggingEnabled}
            description="Save diagnostic events to logs/suonelo.jsonl inside your data folder. Off by default."
            change={debugLoggingEnabled => {
              patch({ debugLoggingEnabled });
              void flush().then(onRefreshStatus).catch(() => undefined);
            }}
          />
        </div>

        <div className="debug-ledger-stats" role="status">
          <div className="debug-stat">
            <span className="debug-stat-label">Status</span>
            <span className="debug-live-state" data-state={liveState}>{liveLabel}</span>
          </div>
          <div className="debug-stat">
            <span className="debug-stat-label">Entries</span>
            <span className="debug-stat-value">
              {status ? status.entryCount.toLocaleString("en-US") : "—"}
            </span>
          </div>
          <div className="debug-stat">
            <span className="debug-stat-label">File size</span>
            <span className="debug-stat-value">
              {status ? formatBytes(status.masterBytes) : "—"}
            </span>
          </div>
          <Button
            className="ghost debug-refresh-btn"
            aria-label="Refresh log status"
            title="Refresh log status"
            onClick={onRefreshStatus}
          >
            <RotateCw className="icon" aria-hidden />
          </Button>
        </div>

        {status && status.backupCount > 0 && (
          <p className="debug-ledger-note">
            {status.backupCount.toLocaleString("en-US")} older version {status.backupCount === 1 ? "backup" : "backups"} kept separately in logs/backups/.
          </p>
        )}

        {status?.lastWriteError && (
          <p className="debug-ledger-alert" role="alert">
            <AlertCircle className="icon" aria-hidden />
            <span>{status.lastWriteError}</span>
          </p>
        )}

        <div className="debug-ledger-actions">
          <Button
            className="with-icon"
            disabled={!hasEntries}
            onClick={() => { void flush().then(onOpenExport).catch(() => undefined); }}
          >
            <Download className="icon" aria-hidden />
            Export logs…
          </Button>
          <Button
            className="ghost danger with-icon debug-clear-btn"
            disabled={!hasEntries}
            onClick={() => { void flush().then(onRequestClear).catch(() => undefined); }}
          >
            <Trash2 className="icon" aria-hidden />
            Clear logs
          </Button>
        </div>
      </div>

      <section className="debug-section" aria-labelledby={verbosityLabelId}>
        <div className="debug-section-head">
          <h3 id={verbosityLabelId}>Verbosity</h3>
          <p>Each level includes everything captured below it.</p>
        </div>
        <MovingChoices
          className="mode-picker debug-verbosity-picker"
          role="group"
          aria-labelledby={verbosityLabelId}
          value={settings.debugLoggingVerbosity}
        >
          {verbosityOptions.map(opt => (
            <Button
              key={opt.value}
              data-choice={opt.value}
              aria-pressed={settings.debugLoggingVerbosity === opt.value}
              onClick={() => {
                patch({ debugLoggingVerbosity: opt.value });
                void flush().catch(() => undefined);
              }}
            >
              {opt.label}
            </Button>
          ))}
        </MovingChoices>
        <ul className="debug-scope-list" aria-label="Included event details">
          {verbosityOptions.map((opt, index) => {
            const included = index <= activeIndex;
            return (
              <li key={opt.value} className="debug-scope-item" data-included={included}>
                <span className="debug-scope-mark" aria-hidden>
                  {included && <Check className="icon" strokeWidth={2.5} />}
                </span>
                <div className="debug-scope-copy">
                  <span className="debug-scope-name">{opt.label}</span>
                  <span className="debug-scope-desc">{opt.help}</span>
                </div>
              </li>
            );
          })}
        </ul>
      </section>

      <section className="debug-section" aria-labelledby={`${verbosityLabelId}-privacy`}>
        <div className="debug-section-head">
          <h3 id={`${verbosityLabelId}-privacy`}>Privacy</h3>
          <p>Logs stay strictly on this device inside your data folder and are never uploaded.</p>
        </div>
        <div className="debug-privacy-grid">
          <div className="debug-privacy-col">
            <strong>Included in logs</strong>
            <p>Unmasked email and account name, app activity, and sanitized Qobuz API responses (including Explore prefetches) in Verbose mode.</p>
          </div>
          <div className="debug-privacy-col" data-tone="redacted">
            <strong>Always redacted</strong>
            <p>Secrets, OAuth codes, billing and device IDs, and signed stream URLs.</p>
          </div>
        </div>
      </section>
    </div>
  );
}
