import { useCallback, useMemo, useRef } from "react";
import { desktop, errorMessage, type BookmarkScope, type Destination, type FileItem, type LargePlan, type SubmissionReport } from "./desktop";
import { matches, type Filter } from "@/components/library";
import type { LyricsModalTarget } from "@/components/lyrics-modal";
import type { Notify } from "@/components/toast";
import type { AppView, FolderFlow, StateSetter } from "./app-types";
import type { Prompt } from "./use-account";
import type { useSettings } from "./use-settings";
import type { useQueue } from "./use-queue";

type Options = Pick<ReturnType<typeof useSettings>, "flush" | "reset"> & Pick<ReturnType<typeof useQueue>, "queue" | "acceptQueue"> & {
  notify: Notify; setPrompt: StateSetter<Prompt | null>; setDeciding: StateSetter<string[]>;
  setView: StateSetter<AppView>; setFilter: StateSetter<Filter>; setLyricsTarget: StateSetter<LyricsModalTarget | null>;
  setFolderFlow: StateSetter<FolderFlow>;
};
export function useAppActions({ flush, reset, queue, acceptQueue, notify, setPrompt, setDeciding, setView,
  setFilter, setLyricsTarget, setFolderFlow }: Options) {
  const queueRef = useRef(queue);
  queueRef.current = queue;

  const run = useCallback(async (action: () => Promise<unknown>, success?: string) => {
    try { await action(); if (success) notify(success, "success"); }
    catch (error) { notify(errorMessage(error), "error"); }
  }, [notify]);

  const resetSettings = useCallback(() => {
    setPrompt({
      kind: "confirm",
      title: "Reset settings?",
      description: "This restores default preferences and keeps credentials, bookmarks, and current jobs.",
      label: "Reset settings",
      action: async () => { await reset(); notify("Settings restored to defaults.", "success"); },
    });
  }, [notify, reset]);

  const clearDownloads = useCallback(() => {
    setPrompt({
      kind: "confirm",
      title: "Clear download list?",
      description: "Queued entries and inactive history will be removed. Active albums will continue. Files on disk will be kept.",
      label: "Clear all",
      action: async () => {
        const result = await desktop.clearDownloads();
        notify(`${result.removed} entries cleared. ${result.protected} active albums retained.`, "success");
      },
    });
  }, [notify]);

  const submission = useCallback((report: SubmissionReport, destination: Destination) => {
    if (!report.accepted.length && !report.invalid.length && !report.duplicates.length) return;
    if (report.accepted.length) {
      setView(destination === "downloads" ? "Downloads" : "Bookmarks");
      if (destination === "downloads") setFilter("Show all");
    }
    const summary = `${report.accepted.length} ${destination === "downloads" ? "queued" : "saved"} · ${report.duplicates.length} duplicate · ${report.invalid.length} invalid`;
    notify(summary, report.invalid.length || report.duplicates.length ? "warning" : report.accepted.length ? "success" : "info");
  }, [notify]);

  const decide = useCallback(async (item: LargePlan, decision: boolean) => {
    await desktop.decideLargeSubmission(item, decision);
    const key = `${item.id}:${item.planRevision}`;
    setDeciding(previous => [...previous, key]);
    void desktop.queueSnapshot().then(acceptQueue).catch(() => undefined);
  }, [acceptQueue]);

  const bookmarkDownload = useCallback((scope: BookmarkScope) => {
    void run(async () => { await flush(); submission(await desktop.downloadBookmarks(scope), "downloads"); });
  }, [flush, run, submission]);

  const downloadsActions = useMemo(() => ({
    cancel: (id: number) => run(() => desktop.cancelJob(id)),
    remove: (id: number) => run(() => desktop.removeJob(id)),
    retry: (id: number) => run(async () => { await flush(); await desktop.retryJob(id); }),
    retryFile: (id: number, fileId: number) => run(async () => { await flush(); await desktop.retryFile(id, fileId); }),
    replaceFile: (id: number, file: FileItem) => {
      const token = file.replacementToken;
      if (!token || !file.conflictPath) return;
      setPrompt({
        kind: "confirm",
        title: "Replace saved audio?",
        description: `Replace ${file.title} at ${file.conflictPath} with this download?`,
        label: "Replace audio",
        action: async () => { await flush(); await desktop.replaceSearchAudio(id, file.id, token); },
      });
    },
    openFolder: (id: number, fileId: number) => run(() => desktop.openContainingFolder(id, fileId)),
    openReleaseFolder: (id: number) => run(() => desktop.openReleaseFolder(id)),
  }), [flush, run]);

  const handleSearchSubmit = useCallback((report: { accepted: unknown[]; skipped: unknown[]; conflicts: unknown[] }, destination: Destination) => {
    const target = destination === "downloads" ? "Downloads" : "Bookmarks";
    const skipped = report.skipped.length + report.conflicts.length;
    const message = `${report.accepted.length} added to ${target}${skipped ? ` · ${skipped} skipped` : ""}.`;
    notify(message, report.accepted.length ? "success" : "info");
  }, [notify]);

  const previewLyrics = useCallback((jobId: number, fileId: number) => {
    const job = queueRef.current.jobs.find(item => item.id === jobId);
    const file = job?.files.find(item => item.id === fileId);
    setLyricsTarget({ jobId, fileId, title: file?.title, artist: job?.subtitle || undefined });
  }, [setLyricsTarget]);

  const openFolderMove = useCallback(() => {
    const current = queueRef.current;
    const hasActive = current.protectedCount > 0 || current.jobs.some(job => job.status === "queued" || job.status === "downloading" || job.status === "retrying");
    setFolderFlow(hasActive ? "blocked" : "move");
  }, [setFolderFlow]);

  const { pending, transfers, filterCounts } = useMemo(() => {
    const queuedIds: number[] = [];
    let activeTransfers = 0;
    const counts = {
      "Show all": queue.jobs.length,
      Complete: 0,
      Downloading: 0,
      Failed: 0,
      Incomplete: 0,
      Queued: 0,
    } satisfies Record<Filter, number>;
    for (const job of queue.jobs) {
      if (job.status === "queued") {
        queuedIds.push(job.id);
        counts.Queued += 1;
      } else if (job.status === "completed") {
        counts.Complete += 1;
      } else if (job.status === "downloading" || job.status === "retrying") {
        counts.Downloading += 1;
      } else if (job.status === "failed") {
        counts.Failed += 1;
      } else if (matches(job, "Incomplete")) {
        counts.Incomplete += 1;
      }
      for (const file of job.files) {
        if (file.status === "downloading") activeTransfers += 1;
      }
    }
    return { pending: queuedIds, transfers: activeTransfers, filterCounts: counts };
  }, [queue.jobs]);
  return { run, resetSettings, clearDownloads, submission, decide, bookmarkDownload, downloadsActions,
    handleSearchSubmit, previewLyrics, openFolderMove, pending, transfers, filterCounts };
}
