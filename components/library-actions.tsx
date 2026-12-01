"use client";

import { Tooltip } from "@base-ui/react/tooltip";
import { Bookmark as BookmarkIcon, FileText, FolderOpen, Play, RotateCw, Trash2, UserRound, X, type LucideIcon } from "lucide-react";
import { useEffect, useId, useMemo, useState, type MouseEvent } from "react";
import { desktop, type FileItem, type Job, type TrackLyrics } from "@/lib/desktop";
import { MarqueeText } from "./ui/marquee-text";
import { Button } from "./ui/primitives";

export function Release({ title, subtitle, url, thumbnail, resourceKind }: {
  title: string; subtitle: string; url: string; thumbnail?: string | null; resourceKind?: string;
}) {
  const [failedImage, setFailedImage] = useState<string | null>(null);
  const artist = resourceKind === "artist";
  const image = thumbnail?.startsWith("data:image/") && thumbnail !== failedImage ? thumbnail : null;
  const coverClass = `cover${artist ? " artist-cover" : ""}`;
  return (
    <>
      {image ? <img className={coverClass} src={image} alt="" width={40} height={40} onError={() => setFailedImage(image)} />
        : <span className={`${coverClass} placeholder-cover`} aria-hidden>
          {artist ? <UserRound className="icon" /> : <BookmarkIcon className="icon" />}
        </span>}
      <div className="release-copy">
        <strong title={title}>{title || url}</strong>
        <MarqueeText text={subtitle || url} title={subtitle || url} />
      </div>
    </>
  );
}

export type ReleaseTooltip = Tooltip.Handle<{ id: string; text: string }>;

export const releaseActions = {
  folder: { Icon: FolderOpen, label: "Open folder", unavailable: "Folder cannot be found" },
  cancel: { Icon: X, label: "Cancel download", unavailable: "Cannot be cancelled" },
  retry: { Icon: RotateCw, label: "Retry download", unavailable: "Retry cannot be done" },
  remove: { Icon: Trash2, label: "Remove from downloads", unavailable: "Cannot be removed" },
};

function TooltipButton({
  Icon, label, tooltipText, tooltip, disabled = false, className, recheck, onClick,
}: {
  Icon: LucideIcon; label: string; tooltipText: string; tooltip: ReleaseTooltip;
  disabled?: boolean; className: string; recheck?: () => void;
  onClick: (event: MouseEvent<HTMLButtonElement>) => void | Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  const effectiveDisabled = disabled || pending;
  const descriptionId = useId();
  const payload = useMemo(() => ({ id: descriptionId, text: tooltipText }), [descriptionId, tooltipText]);

  return (
    <Tooltip.Trigger handle={tooltip} payload={payload}
      render={(props, state) => <Button {...props} aria-describedby={state.open ? descriptionId : undefined} />}
      className={className} aria-label={label} aria-disabled={effectiveDisabled || undefined}
      onFocus={recheck} onPointerEnter={recheck}
      onClick={async event => {
        if (effectiveDisabled) return;
        setPending(true);
        try { await onClick(event); }
        finally { setPending(false); }
      }}>
      <Icon className="icon" aria-hidden />
    </Tooltip.Trigger>
  );
}

export function DownloadActionButton({ Icon, label, unavailable, tooltip, available = true, onAction, recheck, className }: {
  Icon: LucideIcon; label: string; unavailable: string; tooltip: ReleaseTooltip; available?: boolean;
  onAction: () => void | Promise<void>; recheck?: () => void; className?: string;
}) {
  return (
    <TooltipButton Icon={Icon} label={label} tooltipText={available ? label : unavailable}
      tooltip={tooltip} disabled={!available} recheck={recheck}
      className={className ? `with-icon ${className}` : "with-icon"} onClick={() => onAction()} />
  );
}

export function ReleaseFolderButton({ job, open, tooltip }: {
  job: Job; open: () => Promise<void>; tooltip: ReleaseTooltip;
}) {
  const [refresh, setRefresh] = useState(0);
  const [verified, setVerified] = useState(false);
  const evidence = useMemo(() => {
    const kind = job.mode === "booklet" ? "booklet" : "audio";
    const parts: string[] = [];
    for (const file of job.files) {
      if (file.kind === kind && file.status === "completed" && file.path) parts.push(`${file.id}:${file.path}`);
    }
    return parts.join("\0");
  }, [job.files, job.mode]);
  const eligible = evidence.length > 0;

  useEffect(() => {
    if (!eligible) { setVerified(false); return; }
    let active = true;
    void desktop.releaseFolderStatus(job.id).then(result => {
      if (active) setVerified(result.available);
    }).catch(() => { if (active) setVerified(false); });
    return () => { active = false; };
  }, [eligible, evidence, refresh, job.id]);

  const recheck = () => setRefresh(value => value + 1);
  return (
    <DownloadActionButton {...releaseActions.folder} tooltip={tooltip} available={eligible && verified}
      recheck={eligible ? recheck : undefined} onAction={() => open().finally(recheck)} />
  );
}

function lyricsButtonConfig(lyrics: TrackLyrics, title: string, canRetry: boolean) {
  switch (lyrics.state) {
    case "pending":
      return { Icon: FileText, label: `Pending lyrics download for ${title}`, tooltipText: "Pending lyrics download", disabled: true, className: "ghost preview-icon lyrics-icon-pending" };
    case "failed":
      return { Icon: RotateCw, label: `Retry downloading lyrics for ${title}`, tooltipText: "Retry downloading lyrics", disabled: !canRetry, className: "ghost preview-icon" };
    case "unavailable":
      return { Icon: FileText, label: `Lyrics unavailable for ${title}`, tooltipText: "Lyric is unavailable", disabled: true, className: "ghost preview-icon" };
    case "ready":
      return { Icon: FileText, label: `Preview lyrics for ${title}`, tooltipText: "Preview lyrics", disabled: false, className: "ghost preview-icon" };
  }
}

export function PreviewTrackActions({
  jobId, file, canRetry, tooltip, onPlayTrack, onPreviewLyrics, onRetryLyrics,
}: {
  jobId: number; file: FileItem; canRetry: boolean; tooltip: ReleaseTooltip;
  onPlayTrack?: (jobId: number, fileId: number, trigger?: HTMLElement | null) => void | Promise<void>;
  onPreviewLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
  onRetryLyrics?: (jobId: number, fileId: number) => void | Promise<void>;
}) {
  const canPlay = file.kind === "audio" && file.status === "completed";
  const lyrics = file.lyrics ?? null;
  if (!canPlay && !lyrics) return null;

  const lyricsMeta = lyrics ? lyricsButtonConfig(lyrics, file.title, canRetry) : null;

  return (
    <span className="preview-track-actions">
      {canPlay && (
        <TooltipButton Icon={Play} label={`Play ${file.title}`} tooltipText="Play" tooltip={tooltip}
          className="ghost preview-icon" onClick={event => onPlayTrack?.(jobId, file.id, event.currentTarget)} />
      )}
      {lyrics && lyricsMeta && (
        <TooltipButton Icon={lyricsMeta.Icon} label={lyricsMeta.label} tooltipText={lyricsMeta.tooltipText}
          tooltip={tooltip} disabled={lyricsMeta.disabled} className={lyricsMeta.className}
          onClick={() => {
            if (lyrics.state === "failed") return onRetryLyrics?.(jobId, file.id);
            if (lyrics.state === "ready") return onPreviewLyrics?.(jobId, file.id);
          }} />
      )}
    </span>
  );
}
