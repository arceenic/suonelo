import { AlertCircle, Check, RotateCw } from "lucide-react";
import { Button } from "./ui/primitives";

type StatusTone = "info" | "warning" | "error";

function formatShare(matching: number, total: number): string | null {
  if (total <= 0) return null;
  if (matching <= 0) return "0%";
  const pct = Math.round((matching / total) * 100);
  return pct === 0 ? "<1%" : `${pct}%`;
}

export function StatusToggle({
  label,
  tone,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  tone: StatusTone;
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label
      className="debug-status-option"
      data-tone={tone}
      data-checked={checked || undefined}
      data-disabled={disabled || undefined}
    >
      <input
        type="checkbox"
        className="sr-only"
        checked={checked}
        disabled={disabled}
        onChange={e => onChange(e.currentTarget.checked)}
      />
      <span className="debug-status-dot" aria-hidden />
      <span className="debug-status-label">{label}</span>
      <span className="debug-status-check" aria-hidden>
        <Check className="icon" strokeWidth={2.5} />
      </span>
    </label>
  );
}

export function DebugExportSummary({
  summaryTone,
  isErrorTone,
  isWarnTone,
  isLoading,
  countError,
  matchingCount,
  totalCount,
  skippedLines,
  exporting,
  onRetry,
}: {
  summaryTone: "error" | "warn" | "loading" | "ready" | "empty";
  isErrorTone: boolean;
  isWarnTone: boolean;
  isLoading: boolean;
  countError: string;
  matchingCount: number | null;
  totalCount: number;
  skippedLines: number;
  exporting: boolean;
  onRetry: () => void;
}) {
  const shareLabel = !isLoading && !isErrorTone && !isWarnTone && matchingCount !== null
    ? formatShare(matchingCount, totalCount)
    : null;
  const barWidth = !isLoading && !isErrorTone && !isWarnTone && matchingCount !== null && totalCount > 0
    ? `${Math.min(100, Math.max(0, (matchingCount / totalCount) * 100))}%`
    : undefined;

  return (
    <div className="debug-export-summary" data-tone={summaryTone} role={isErrorTone ? "alert" : "status"}>
      <div className="debug-export-summary-head">
        {isErrorTone ? (
          <span className="debug-export-status-line">
            <AlertCircle className="icon" aria-hidden />
            <span>{countError ? `Could not count entries: ${countError}` : "Start date must be on or before end date."}</span>
          </span>
        ) : isWarnTone ? (
          <span className="debug-export-status-line">
            <AlertCircle className="icon" aria-hidden />
            <span>Select at least one status to export.</span>
          </span>
        ) : isLoading ? (
          <span className="debug-export-status-line">
            <span className="import-spinner" aria-hidden />
            <span>Counting matching entries…</span>
          </span>
        ) : (
          <span className="debug-export-count">
            <strong>{matchingCount?.toLocaleString("en-US")}</strong>
            <span>of {totalCount.toLocaleString("en-US")} {totalCount === 1 ? "entry" : "entries"}</span>
          </span>
        )}
        {countError ? (
          <Button className="ghost debug-retry-btn" disabled={exporting} onClick={onRetry}>
            <RotateCw className="icon" aria-hidden /> Retry
          </Button>
        ) : shareLabel && (
          <span className="debug-export-share" data-zero={matchingCount === 0 || undefined}>{shareLabel}</span>
        )}
      </div>

      <div className="debug-proportion-track" data-loading={isLoading || undefined} data-tone={summaryTone} aria-hidden>
        <span className="debug-proportion-fill" style={isLoading ? undefined : { width: barWidth ?? "0%" }} />
      </div>

      {summaryTone === "ready" && <p className="debug-export-summary-note">Ready to save.</p>}
      {summaryTone === "empty" && (
        <p className="debug-export-summary-note">No entries match these filters. Adjust the date range or statuses.</p>
      )}
      {summaryTone === "ready" && skippedLines > 0 && (
        <p className="debug-export-summary-note" data-tone="warn">
          {skippedLines.toLocaleString("en-US")} unreadable {skippedLines === 1 ? "line" : "lines"} will be skipped.
        </p>
      )}
    </div>
  );
}
