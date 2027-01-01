import { save } from "@tauri-apps/plugin-dialog";
import { AlertCircle, Download, X } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import {
  desktop,
  errorMessage,
  type DateRangePreset,
  type DebugLogExportCountDto,
  type DebugLogExportFilter,
} from "@/lib/desktop";
import { useDialogExit } from "@/lib/motion";
import { DebugExportSummary, StatusToggle } from "./debug-export-summary";
import type { Notify } from "./toast";
import { Modal } from "./ui/modal";
import { MovingChoices } from "./ui/moving-choices";
import { Button, Field } from "./ui/primitives";

const LOCAL_DATE_PATTERN = /^(\d{4})-(\d{2})-(\d{2})$/;

const presetOptions: { value: DateRangePreset; label: string }[] = [
  { value: "all_time", label: "All time" },
  { value: "last24_hours", label: "24 hours" },
  { value: "last7_days", label: "7 days" },
  { value: "last30_days", label: "30 days" },
  { value: "custom", label: "Custom" },
];

function localDateBound(dateText: string, endOfDay: boolean): number | null {
  const match = LOCAL_DATE_PATTERN.exec(dateText.trim());
  if (!match) return null;
  const [year, month, day] = [Number(match[1]), Number(match[2]) - 1, Number(match[3])];
  const ms = (endOfDay ? new Date(year, month, day, 23, 59, 59, 999) : new Date(year, month, day, 0, 0, 0, 0)).getTime();
  return Number.isFinite(ms) ? ms : null;
}

function localDateStamp(): string {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
}

export function DebugLogExportDialog({ flush, notify, close, onExported }: {
  flush: () => Promise<void>; notify: Notify; close: () => void; onExported: () => void;
}) {
  const [preset, setPreset] = useState<DateRangePreset>("all_time");
  const [fromDate, setFromDate] = useState("");
  const [toDate, setToDate] = useState("");
  const [includeInfo, setIncludeInfo] = useState(true);
  const [includeWarning, setIncludeWarning] = useState(true);
  const [includeError, setIncludeError] = useState(true);
  const [countResult, setCountResult] = useState<DebugLogExportCountDto | null>(null);
  const [countError, setCountError] = useState("");
  const [countAttempt, setCountAttempt] = useState(0);
  const [counting, setCounting] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState("");
  const seqRef = useRef(0);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const { leaving, dismiss } = useDialogExit(dialogRef, close, exporting);
  const dateRangeLabelId = useId();
  const dateHintId = useId();
  const today = useMemo(() => localDateStamp(), []);

  const isCustom = preset === "custom";
  const startTsMs = isCustom ? localDateBound(fromDate, false) : null;
  const endTsMs = isCustom ? localDateBound(toDate, true) : null;
  const invalidRange = isCustom && startTsMs !== null && endTsMs !== null && startTsMs > endTsMs;
  const hasStatus = includeInfo || includeWarning || includeError;

  const filter = useMemo<DebugLogExportFilter>(() => ({
    preset, startTsMs, endTsMs, includeInfo, includeWarning, includeError,
  }), [preset, startTsMs, endTsMs, includeInfo, includeWarning, includeError]);

  useEffect(() => {
    const seq = ++seqRef.current;
    setCountError("");
    if (!hasStatus || invalidRange) { setCountResult(null); setCounting(false); return; }
    setCounting(true);
    const timer = setTimeout(() => {
      desktop.countDebugLogExport(filter)
        .then(result => { if (seqRef.current === seq) { setCountResult(result); setCounting(false); } })
        .catch(err => { if (seqRef.current === seq) { setCountResult(null); setCountError(errorMessage(err)); setCounting(false); } });
    }, 150);
    return () => clearTimeout(timer);
  }, [filter, hasStatus, invalidRange, countAttempt]);

  const matchingCount = countResult?.matchingCount ?? null;
  const isErrorTone = Boolean(countError) || invalidRange;
  const isWarnTone = !isErrorTone && !hasStatus;
  const isLoading = !isErrorTone && !isWarnTone && (counting || matchingCount === null);
  const summaryTone = isErrorTone ? "error" : isWarnTone ? "warn" : isLoading ? "loading" : matchingCount ? "ready" : "empty";

  async function handleExport() {
    setError("");
    setExporting(true);
    try {
      await flush();
      const chosen = await save({
        defaultPath: `suonelo-debug-log-${localDateStamp()}.txt`,
        filters: [{ name: "Text files", extensions: ["txt"] }],
      });
      if (!chosen) return;
      const result = await desktop.exportDebugLogs(filter, chosen);
      notify(`Exported ${result.exportedCount.toLocaleString("en-US")} log ${result.exportedCount === 1 ? "entry" : "entries"}.`, "success");
      onExported();
    } catch (err) {
      const msg = errorMessage(err);
      setError(msg);
      notify(msg, "error");
    } finally {
      setExporting(false);
    }
  }

  return (
    <Modal
      title="Export debug logs"
      description="Save matching entries as a UTF-8 text report, ordered newest to oldest."
      className="debug-export-dialog"
      dialogRef={dialogRef}
      motion={leaving ? "exit" : "enter"}
      busy={exporting || leaving}
      cancel={dismiss}
      heading={titleId => (
        <div className="preview-dialog-head">
          <h2 id={titleId}>Export debug logs</h2>
          <Button className="ghost debug-export-close" aria-label="Close export dialog" disabled={exporting || leaving} onClick={dismiss}>
            <X className="icon" aria-hidden />
          </Button>
        </div>
      )}
    >
      <div className="debug-export-body">
        <div className="debug-field-group">
          <span className="debug-field-label" id={dateRangeLabelId}>Date range</span>
          <MovingChoices className="mode-picker debug-preset-picker" role="group" aria-labelledby={dateRangeLabelId} value={preset}>
            {presetOptions.map(opt => (
              <Button key={opt.value} data-choice={opt.value} data-initial-focus={opt.value === "all_time" || undefined}
                aria-pressed={preset === opt.value} disabled={exporting} onClick={() => setPreset(opt.value)}>
                {opt.label}
              </Button>
            ))}
          </MovingChoices>
          <div className="debug-date-collapse" data-open={isCustom} inert={!isCustom} aria-hidden={!isCustom}>
            <div className="debug-date-inner">
              <div className="debug-date-row">
                <Field label="From">
                  <input type="date" value={fromDate} max={toDate || today} disabled={exporting}
                    aria-invalid={invalidRange || undefined} aria-describedby={dateHintId}
                    onChange={e => setFromDate(e.currentTarget.value)} />
                </Field>
                <Field label="To">
                  <input type="date" value={toDate} min={fromDate || undefined} max={today} disabled={exporting}
                    aria-invalid={invalidRange || undefined} aria-describedby={dateHintId}
                    onChange={e => setToDate(e.currentTarget.value)} />
                </Field>
                <p className="debug-date-hint" id={dateHintId}>
                  Leave either date blank for an open-ended range. Uses local dates; report timestamps are in UTC.
                </p>
              </div>
            </div>
          </div>
        </div>

        <fieldset className="debug-field-group" disabled={exporting}>
          <legend className="debug-field-label">Include statuses</legend>
          <div className="debug-status-checks">
            <StatusToggle label="Info" tone="info" checked={includeInfo} disabled={exporting} onChange={setIncludeInfo} />
            <StatusToggle label="Warning" tone="warning" checked={includeWarning} disabled={exporting} onChange={setIncludeWarning} />
            <StatusToggle label="Error" tone="error" checked={includeError} disabled={exporting} onChange={setIncludeError} />
          </div>
        </fieldset>

        <DebugExportSummary
          summaryTone={summaryTone} isErrorTone={isErrorTone} isWarnTone={isWarnTone} isLoading={isLoading}
          countError={countError} matchingCount={matchingCount} totalCount={countResult?.totalCount ?? 0}
          skippedLines={countResult?.skippedCorruptLines ?? 0} exporting={exporting}
          onRetry={() => setCountAttempt(n => n + 1)}
        />

        {error && (
          <div className="debug-export-error" role="alert">
            <AlertCircle className="icon" aria-hidden />
            <span>{error}</span>
          </div>
        )}
      </div>

      <div className="actions debug-export-actions">
        <Button disabled={exporting || leaving} onClick={dismiss}>Cancel</Button>
        <Button className="primary with-icon" aria-busy={exporting}
          disabled={exporting || leaving || counting || Boolean(countError) || !hasStatus || invalidRange || !matchingCount}
          onClick={() => void handleExport()}>
          {exporting ? <span className="import-spinner debug-btn-spinner" aria-hidden /> : <Download className="icon" aria-hidden />}
          {exporting ? "Exporting…" : "Export logs…"}
        </Button>
      </div>
    </Modal>
  );
}
