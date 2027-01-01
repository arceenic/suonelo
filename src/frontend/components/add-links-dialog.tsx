import { readText } from "@tauri-apps/plugin-clipboard-manager";
import { Bookmark, Check, Clipboard, FileText, Plus, Upload, X } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { desktop, errorMessage, type Destination, type SubmissionReport } from "@/lib/desktop";
import { useDialogExit } from "@/lib/motion";
import { isMac } from "@/lib/platform";
import { useLinkImport } from "@/lib/use-link-import";
import { QualityPicker } from "./quality-picker";
import { Modal } from "./ui/modal";
import { Button, Field } from "./ui/primitives";

export function AddLinks({ close, onSuccess, beforeQueue, initialQuality, allowFallback, previewOnly, tokenForm, mode }: {
  close: () => void; onSuccess: (report: SubmissionReport, destination: Destination) => void;
  beforeQueue: () => Promise<void>;
  initialQuality: number; allowFallback: boolean; previewOnly?: boolean; tokenForm?: boolean; mode: string;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [report, setReport] = useState<SubmissionReport>();
  const input = useRef<HTMLTextAreaElement>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const { leaving, dismiss } = useDialogExit(dialog, close, busy);
  const file = useLinkImport(dialog, input, busy || leaving);
  const [quality, setQuality] = useState(initialQuality);
  const attachment = file.attachment;
  const sourceText = attachment?.content ?? text;
  const inputMode = file.reading ? "checking" : attachment ? "attached" : file.hover ? "drag" : "text";
  const hintId = useId();
  const importErrorId = useId();

  useEffect(() => {
    if (!attachment) return;
    const frame = requestAnimationFrame(() => dialog.current?.querySelector<HTMLElement>(".attachment-remove")?.focus({ preventScroll: true }));
    return () => cancelAnimationFrame(frame);
  }, [attachment]);

  async function submit(destination: Destination) {
    if (busy || file.reading || !sourceText.trim()) return;
    setBusy(true);
    setError("");
    setReport(undefined);
    try {
      if (destination === "downloads") await beforeQueue();
      const sendLinks = attachment ? desktop.submitImportedLinks : desktop.submitLinks;
      const result = await sendLinks(sourceText, destination, destination === "downloads" && !previewOnly ? quality : undefined);
      onSuccess(result, destination);
      if (result.invalid.length || result.duplicates.length) {
        setReport(result);
      } else if (result.accepted.length) {
        dismiss();
      }
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  async function paste() {
    const request = file.generation.current;
    try {
      const pasted = await readText();
      if (!file.alive.current || request !== file.generation.current) return;
      setText(pasted);
      setError("");
      setReport(undefined);
      file.clearError();
      input.current?.focus();
    } catch {
      setError(`Clipboard text is unavailable. Press ${isMac ? "⌘V" : "Ctrl+V"} in the URL field to paste.`);
    }
  }

  return (
    <Modal title="Add links" description="Paste one or more Qobuz URLs. Put each link on a new line."
      cancel={dismiss} busy={busy || leaving} dialogRef={dialog} className="add-links" motion={leaving ? "exit" : "enter"}>
      <form onSubmit={event => { event.preventDefault(); void submit("downloads"); }}>
        <div className="actions import-toolbar">
          <Button className="with-icon" disabled={busy || file.reading || Boolean(attachment)} onClick={paste}>
            <Clipboard className="icon" aria-hidden /> Paste from clipboard
          </Button>
          <Button className="with-icon" disabled={busy || file.reading || Boolean(attachment)} onClick={file.choose}>
            <FileText className="icon" aria-hidden /> Add TXT file
          </Button>
        </div>
        <div className="import-region" data-mode={inputMode} aria-busy={file.reading}>
          <div className="import-panel import-text" inert={inputMode !== "text"} aria-hidden={inputMode !== "text"}>
            <Field label="Qobuz URLs">
              <textarea ref={input} data-initial-focus spellCheck={false} value={text}
                aria-describedby={`${hintId} ${importErrorId}`} placeholder="https://play.qobuz.com/album/…"
                onChange={event => { setText(event.target.value); setError(""); setReport(undefined); file.clearError(); }} />
            </Field>
          </div>
          <div className="import-panel import-drop" inert={inputMode !== "drag"} aria-hidden={inputMode !== "drag"}>
            <Upload className="icon" aria-hidden /><strong>Drop one text file here</strong><p>UTF-8 .txt · up to 2 MB</p>
          </div>
          <div className="import-panel import-check" inert={inputMode !== "checking"} aria-hidden={inputMode !== "checking"}>
            <span className="import-spinner" aria-hidden /> Checking text file…
            <Button className="ghost" onClick={file.remove}>Cancel import</Button>
          </div>
          <div className="import-panel import-attached" inert={inputMode !== "attached"} aria-hidden={inputMode !== "attached"}>
            {attachment && (
              <div className="attachment-card">
                <span className="attachment-file"><FileText className="icon" aria-hidden /></span>
                <div className="attachment-copy">
                  <strong className="attachment-name">{attachment.filename}</strong>
                  <span className="attachment-meta">TXT · {attachment.sizeBytes.toLocaleString("en-US")} bytes · UTF-8</span>
                  <span className="attachment-valid"><Check className="icon" aria-hidden /> Valid · {attachment.totalUrls} URLs · {attachment.uniqueUrls} unique
                    {attachment.duplicates > 0 && ` · ${attachment.duplicates} duplicates`}</span>
                </div>
                <Button className="attachment-remove" disabled={busy} aria-label={`Remove ${attachment.filename}`}
                  onClick={() => { file.remove(); setReport(undefined); setError(""); }}>
                  <X className="icon" aria-hidden />
                </Button>
              </div>
            )}
          </div>
        </div>
        <p className="import-hint" id={hintId}>Drag and drop one .txt file into this dialog, or choose Add TXT file. UTF-8 · up to 2 MB.</p>
        <div className="import-announcement" role="status">{file.announcement}</div>
        <div className="import-error" id={importErrorId} role="alert">
          {file.error && <p>{file.error}</p>}
          {file.issues.length > 0 && <ul>{file.issues.map((issue, index) => <li key={index}>Line {issue.line} · {issue.url} · {issue.reason}</li>)}</ul>}
        </div>
        {previewOnly ? <p className="notice">Audio downloads will save MP3 previews where available.</p>
          : <QualityPicker value={quality} change={setQuality} allowFallback={allowFallback} previewFallback={tokenForm} mode={mode} disabled={busy} />}
        {error && <p className="notice error" role="alert">{error}</p>}
        {report && (
          <div className="submission-report" role="alert">
            <div>{report.accepted.length} accepted · {report.duplicates.length} duplicate · {report.invalid.length} invalid</div>
            <ul>
              {report.accepted.map((url, index) => <li className="accepted" key={`accepted-${index}`}>{url} — accepted.</li>)}
              {report.duplicates.map((url, index) => <li key={`duplicate-${index}`}>{url} — already in this destination.</li>)}
              {report.invalid.map(({ url, reason }, index) => <li key={`invalid-${index}`}>{url} — {reason}</li>)}
            </ul>
          </div>
        )}
        <div className="actions">
          <Button className="with-icon" disabled={busy} onClick={dismiss}><X className="icon" aria-hidden /> {report?.accepted.length ? "Close" : "Cancel"}</Button>
          <Button className="with-icon" disabled={busy || file.reading || !sourceText.trim()} onClick={() => submit("bookmarks")}>
            <Bookmark className="icon" aria-hidden /> Bookmark
          </Button>
          <Button className="primary with-icon" disabled={busy || file.reading || !sourceText.trim()} type="submit"><Plus className="icon" aria-hidden /> Add to queue</Button>
        </div>
      </form>
    </Modal>
  );
}
