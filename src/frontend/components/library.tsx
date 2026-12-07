import { isMac } from "@/lib/platform";
import { Tooltip } from "@base-ui/react/tooltip";
import { ChevronRight, Download, FilePenLine, FolderOpen, Plus, RotateCw, Trash2 } from "lucide-react";
import { Fragment, memo, useId, useMemo, useRef, useState, type RefObject } from "react";
import type { Bookmark, BookmarkScope, FileItem, Job } from "@/lib/desktop";
import {
  DownloadActionButton, PreviewTrackActions, Release, releaseActions, ReleaseFolderButton, type ReleaseTooltip,
} from "./library-actions";
import { Button, interactiveTarget, Progress } from "./ui/primitives";
import { ReleaseDetails } from "./ui/release-details";
import { RollingPercent } from "./ui/rolling-percent";

export const filters = ["Show all", "Complete", "Downloading", "Failed", "Incomplete", "Queued"] as const;
export type Filter = typeof filters[number];

function primaryFiles(job: Job) {
  const kind = job.mode === "booklet" ? "booklet" : "audio";
  return job.files.filter(file => file.kind === kind);
}

export function matches(job: Job, filter: Filter) {
  if (filter === "Complete") return job.status === "completed";
  if (filter === "Show all" || filter.toLowerCase() === job.status) return true;
  if (filter === "Downloading" && job.status === "retrying") return true;
  if (filter !== "Incomplete" || job.status !== "cancelled") return false;
  const files = primaryFiles(job);
  return files.some(file => file.status === "completed") && files.some(file => file.status !== "completed");
}

const labels = {
  queued: "Queued", downloading: "Downloading", completed: "Completed",
  failed: "Failed", incomplete: "Incomplete", cancelled: "Cancelled",
  retrying: "Retrying", unavailable: "Unavailable",
};

const kindLabels: Record<Exclude<FileItem["kind"], "lyrics">, string> = {
  artwork: "Cover", booklet: "Booklet", audio: "Track", playlist: "Playlist",
};

export function AddLinkButton({ onClick, ref }: { onClick: () => void; ref?: RefObject<HTMLButtonElement | null> }) {
  return (
    <Button ref={ref} className="primary with-icon" data-action="add" aria-keyshortcuts={isMac ? "Meta+N" : "Control+N"} onClick={onClick}>
      <Plus className="icon" aria-hidden /> Add link <kbd>{isMac ? "⌘N" : "Ctrl+N"}</kbd>
    </Button>
  );
}

function fileSize(file: FileItem) {
  if (file.finalSizeBytes != null) return `${(file.finalSizeBytes / 1_000_000).toFixed(1)} MB`;
  if (file.totalBytes != null) return `${(file.receivedBytes / 1_000_000).toFixed(1)} / ${(file.totalBytes / 1_000_000).toFixed(1)} MB`;
  return file.receivedBytes > 0 ? `${(file.receivedBytes / 1_000_000).toFixed(1)} MB / unknown` : "—";
}

function fileStatus(file: FileItem) {
  if (file.phase === "processing") return "Processing";
  if (file.phase === "connecting") return "Connecting";
  if (file.phase === "transferring") return file.progress === null ? "Unknown total" : <RollingPercent value={file.progress} />;
  return labels[file.status];
}

function Files({
  jobId, files, bookletOnly, canRetry, retry, openFolder, replace, paused, tooltip,
  onPlayTrack, onPreviewLyrics, onRetryLyrics,
}: {
  jobId: number; files: FileItem[]; bookletOnly: boolean; canRetry: boolean;
  retry: (id: number) => Promise<void>; openFolder: (id: number) => Promise<void>;
  replace: (file: FileItem) => void; paused: boolean; tooltip: ReleaseTooltip;
  onPlayTrack?: (jobId: number, fileId: number, trigger?: HTMLElement | null) => void | Promise<void>;
  onPreviewLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
  onRetryLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
}) {
  let lastGroup: string | null = null;
  const visible = files.filter((file): file is FileItem & { kind: Exclude<FileItem["kind"], "lyrics"> } => file.kind !== "lyrics");
  return visible.map(file => {
    const primary = file.kind === (bookletOnly ? "booklet" : "audio");
    const disc = `Disc ${file.disc ?? 1}`;
    const group = bookletOnly ? file.album : [file.album, disc].filter(Boolean).join(" · ");
    const showGroup = primary && group && group !== lastGroup;
    if (primary) lastGroup = group ?? null;
    const transferring = file.phase === "transferring" || file.phase === "connecting";
    return (
      <Fragment key={file.id}>
        {showGroup && <div className="disc">{group}</div>}
        <div className="track">
          <div className="file-copy" title={file.conflictPath ?? file.path ?? undefined}>
            {file.kind !== "audio" && `${kindLabels[file.kind]} · `}{file.title}
            {file.quality && <span className="quality"> · {file.quality}</span>}
            {file.reused && <span className="quality"> · Verified existing file</span>}
            {file.reason && <div className={primary && file.status === "failed" ? "notice error" : "notice"}>{file.reason}</div>}
            {file.conflictPath && <div className="conflict-path"><code>{file.conflictPath}</code></div>}
            {file.status === "downloading" && <Progress value={file.progress ?? null} active={transferring} paused={paused}
              label={`${file.title} ${file.phase || "transfer"}`} />}
          </div>
          <span className="file-status">
            {file.kind === "audio" && (
              <PreviewTrackActions jobId={jobId} file={file} canRetry={canRetry} tooltip={tooltip}
                onPlayTrack={onPlayTrack} onPreviewLyrics={onPreviewLyrics} onRetryLyrics={onRetryLyrics} />
            )}
            <span className="file-info">
              <span className="file-size">{fileSize(file)}</span>
              <span className={`status ${file.status}`}>{fileStatus(file)}</span>
            </span>
            {file.conflictPath && (
              <DownloadActionButton tooltip={tooltip} Icon={FolderOpen} label="Open containing folder"
                unavailable="Folder cannot be opened" onAction={() => openFolder(file.id)} />
            )}
            {file.status === "failed" && file.independentRetry && (
              <DownloadActionButton tooltip={tooltip} Icon={RotateCw} label={`Retry ${kindLabels[file.kind].toLowerCase()}`}
                unavailable="Retry cannot be done" available={canRetry} onAction={() => retry(file.id)} />
            )}
            {file.status === "failed" && file.conflictPath && file.replacementToken && (
              <DownloadActionButton tooltip={tooltip} Icon={FilePenLine} label="Replace saved audio" className="danger"
                unavailable="Cannot replace saved audio" available={canRetry} onAction={() => replace(file)} />
            )}
          </span>
        </div>
      </Fragment>
    );
  });
}

interface JobActions {
  retry: (id: number) => Promise<void>;
  retryFile: (jobId: number, fileId: number) => Promise<void>;
  replaceFile: (jobId: number, file: FileItem) => void;
  openFolder: (jobId: number, fileId: number) => Promise<void>;
  openReleaseFolder: (id: number) => Promise<void>;
  cancel: (id: number) => Promise<void>;
  remove: (id: number) => Promise<void>;
}

const QueueEntry = memo(function QueueEntry({
  job, actions, open, toggle, paused, tooltip, onPlayTrack, onPreviewLyrics, onRetryLyrics,
}: {
  job: Job; actions: JobActions; open: boolean; toggle: (id: number) => void; paused: boolean; tooltip: ReleaseTooltip;
  onPlayTrack?: (jobId: number, fileId: number, trigger?: HTMLElement | null) => void | Promise<void>;
  onPreviewLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
  onRetryLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
}) {
  const details = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const files = primaryFiles(job);
  const completed = files.filter(file => file.status === "completed");
  const formats = Array.from(new Set(completed.flatMap(file => file.quality ? [file.quality] : [])));
  const downloading = job.status === "downloading" || job.status === "retrying";
  const active = downloading || job.status === "queued";
  const releaseProgress = job.progress ?? 0;
  function toggleDetails() {
    if (open && document.getElementById(details)?.contains(document.activeElement)) trigger.current?.focus();
    toggle(job.id);
  }
  return (
    <article className={open ? "entry open" : "entry"}>
      <div className="job" onClick={event => { if (!interactiveTarget(event.target)) toggleDetails(); }}>
        <div className="release">
          <Button ref={trigger} className="ghost chevron" aria-expanded={open} aria-controls={details} onClick={toggleDetails}
            aria-label={`File details for ${job.title || job.url}`}>
            <ChevronRight className="icon" aria-hidden />
          </Button>
          <Release title={job.title} subtitle={job.subtitle} url={job.url} thumbnail={job.thumbnail} resourceKind={job.resourceKind} />
        </div>
        <div>
          <span className={`status ${job.status}`} title={job.reason ?? undefined}>
            {downloading ? <RollingPercent value={releaseProgress} /> : labels[job.status]}
          </span>
          {job.reason && <span className="row-reason" title={job.reason}>{job.reason}</span>}
          {active && <Progress value={releaseProgress} label="Release download progress" active={downloading} paused={paused} />}
        </div>
        <div className="qcol quality">
          {job.mode === "booklet" ? "PDF" : formats.length === 1 ? formats[0] : formats.length > 1 ? "Mixed quality" : "—"}
          {files.length > 0 && ` · ${completed.length}/${files.length}${job.mode === "booklet" ? "" : " tracks"}`}
        </div>
        <div className="actions">
          <ReleaseFolderButton job={job} tooltip={tooltip} open={() => actions.openReleaseFolder(job.id)} />
          <DownloadActionButton {...releaseActions.cancel} tooltip={tooltip} available={active} onAction={() => actions.cancel(job.id)} />
          <DownloadActionButton {...releaseActions.retry} tooltip={tooltip}
            available={job.canRetry ?? (active ? job.driveBlocked === true : job.status !== "completed")}
            onAction={() => actions.retry(job.id)} />
          <DownloadActionButton {...releaseActions.remove} tooltip={tooltip} onAction={() => actions.remove(job.id)} />
        </div>
      </div>
      <ReleaseDetails id={details} open={open}>
        {job.reason && <div className={job.status === "failed" ? "notice error" : "notice"}>{job.reason}</div>}
        <Files jobId={job.id} files={job.files} paused={paused} bookletOnly={job.mode === "booklet"} canRetry={!active}
          tooltip={tooltip} retry={fileId => actions.retryFile(job.id, fileId)}
          replace={file => actions.replaceFile(job.id, file)} openFolder={fileId => actions.openFolder(job.id, fileId)}
          onPlayTrack={onPlayTrack}
          onPreviewLyrics={onPreviewLyrics}
          onRetryLyrics={onRetryLyrics} />
        {!job.reason && job.files.length === 0 && <p className="notice">Waiting for the file plan.</p>}
      </ReleaseDetails>
    </article>
  );
});

export function Downloads({
  jobs, filter, actions, expanded, toggle, paused, tooltipContainer, onPlayTrack, onPreviewLyrics, onRetryLyrics,
}: {
  jobs: Job[]; filter: Filter; actions: JobActions; expanded: Set<number>; toggle: (id: number) => void; paused: boolean;
  tooltipContainer: RefObject<HTMLDivElement | null>;
  onPlayTrack?: (jobId: number, fileId: number, trigger?: HTMLElement | null) => void | Promise<void>;
  onPreviewLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
  onRetryLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
}) {
  const [tooltip] = useState<ReleaseTooltip>(() => Tooltip.createHandle());
  const shown = useMemo(() => jobs.filter(job => matches(job, filter)), [jobs, filter]);
  return (
    <Tooltip.Provider delay={250}>
      <section className="panel" aria-label="Download queue" data-motion-surface>
        <div className="columns"><span>Release</span><span>Status</span><span className="qcol">Format / Files</span><span>Actions</span></div>
        {shown.map(job => <QueueEntry key={job.id} job={job} actions={actions} open={expanded.has(job.id)} paused={paused}
          toggle={toggle} tooltip={tooltip} onPlayTrack={onPlayTrack} onPreviewLyrics={onPreviewLyrics} onRetryLyrics={onRetryLyrics} />)}
        {shown.length === 0 && <p className="empty">{filter === "Show all" ? "No downloads." : filter === "Complete" ? "No completed downloads." : `No ${filter.toLowerCase()} jobs.`}</p>}
      </section>
      <Tooltip.Root handle={tooltip}>
        {({ payload }) => (
          <Tooltip.Portal className="release-tooltip-portal" container={tooltipContainer}>
            <Tooltip.Positioner className="release-tooltip-position" side="top" sideOffset={8} collisionPadding={8} positionMethod="fixed">
              <Tooltip.Popup className="release-tooltip" role="tooltip" id={payload?.id}>
                {payload?.text}
                <Tooltip.Arrow className="release-tooltip-arrow" />
              </Tooltip.Popup>
            </Tooltip.Positioner>
          </Tooltip.Portal>
        )}
      </Tooltip.Root>
    </Tooltip.Provider>
  );
}

export function Bookmarks({
  bookmarks, selected, toggle, deselect, download, remove, clear, retry,
}: {
  bookmarks: Bookmark[]; selected: Set<number>; toggle: (id: number) => void; deselect: () => void;
  download: (scope: BookmarkScope) => void; remove: (ids: number[]) => void; clear: () => void; retry: (id: number) => void;
}) {
  return (
    <section className="panel" aria-label="Saved links" data-motion-surface>
      <div className="toolbar">
        <Button className="with-icon" disabled={!selected.size} onClick={() => download({ kind: "selected", ids: [...selected] })}>
          <Download className="icon" aria-hidden /> Download selected
        </Button>
        <Button className="with-icon" disabled={!selected.size} onClick={() => remove([...selected])}>
          <Trash2 className="icon" aria-hidden /> Remove selected
        </Button>
        <Button className="with-icon" disabled={!bookmarks.length} onClick={() => download({ kind: "all" })}>
          <Download className="icon" aria-hidden /> Download all
        </Button>
        <Button className="ghost" disabled={!selected.size} onClick={deselect}>Deselect all</Button>
        <Button className="danger with-icon" disabled={!bookmarks.length} onClick={clear}>
          <Trash2 className="icon" aria-hidden /> Clear all
        </Button>
      </div>
      {bookmarks.map(bookmark => {
        const name = bookmark.albumName || bookmark.title || bookmark.url;
        const depth = bookmark.bitDepth ? `${bookmark.bitDepth}-bit` : "";
        const rate = bookmark.samplingRate ? `${bookmark.samplingRate >= 1000 ? bookmark.samplingRate / 1000 : bookmark.samplingRate} kHz` : "";
        return (
          <article className="bookmark" key={bookmark.id} onClick={event => { if (!interactiveTarget(event.target)) toggle(bookmark.id); }}>
            <input type="checkbox" aria-label={`Select ${name}`} checked={selected.has(bookmark.id)} onChange={() => toggle(bookmark.id)} />
            <div className="release">
              <Release title={name} subtitle={[bookmark.albumArtist, bookmark.url].filter(Boolean).join(" · ")} url={bookmark.url}
                thumbnail={bookmark.thumbnail} resourceKind={bookmark.resourceKind} />
            </div>
            <span className="quality">{[depth, rate].filter(Boolean).join(" / ") || "—"}</span>
            <Button className="with-icon" onClick={() => download({ kind: "single", id: bookmark.id })}>
              <Download className="icon" aria-hidden /> Download
            </Button>
            {bookmark.reason && (
              <div className="bookmark-warning notice">
                <span>{bookmark.reason}</span>
                <Button className="with-icon" onClick={() => retry(bookmark.id)}><RotateCw className="icon" aria-hidden /> Retry</Button>
              </div>
            )}
          </article>
        );
      })}
      {!bookmarks.length && <p className="empty">No saved links.</p>}
    </section>
  );
}
