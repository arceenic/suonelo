import { useCallback, useEffect, useRef, useState } from "react";
import { desktop, type Bookmark, type QueueEvent, type QueueSnapshot } from "./desktop";
import type { Notify } from "@/components/toast";
import { observeQueue } from "./queue-subscriptions";

export const emptyQueue: QueueSnapshot = {
  revision: -1,
  jobs: [],
  confirmations: [],
  canClear: false,
  protectedCount: 0,
  bytesPerSecond: 0,
  effectiveMode: "sequential",
  requestedMode: "sequential",
  liveLimit: 1,
  paused: false,
  canPause: false,
};

function toggleSetId(setter: React.Dispatch<React.SetStateAction<Set<number>>>, id: number) {
  setter(previous => {
    const next = new Set(previous);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    return next;
  });
}

export function useQueue(notify: Notify) {
  const [queue, setQueue] = useState(emptyQueue);
  const [bookmarks, setBookmarks] = useState<Bookmark[]>([]);
  const [selected, setSelected] = useState<Set<number>>(() => new Set());
  const [expanded, setExpanded] = useState<Set<number>>(() => new Set());
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);

  const queueRevision = useRef(-1);
  const gapFetching = useRef<(() => boolean) | undefined>(undefined);
  const speedRef = useRef(0);
  const speedListenersRef = useRef<Set<() => void> | null>(null);
  const speedListeners = speedListenersRef.current ??= new Set();

  const emitSpeed = useCallback((bytesPerSecond: number) => {
    if (speedRef.current === bytesPerSecond) return;
    speedRef.current = bytesPerSecond;
    for (const listener of speedListeners) listener();
  }, [speedListeners]);

  const subscribeSpeed = useCallback((listener: () => void) => {
    speedListeners.add(listener);
    return () => { speedListeners.delete(listener); };
  }, [speedListeners]);

  const getSpeed = useCallback(() => speedRef.current, []);

  const applyBookmarks = useCallback((incoming: Bookmark[]) => {
    setBookmarks(incoming);
    setSelected(previous => {
      if (previous.size === 0) return previous;
      const ids = new Set(incoming.map(bookmark => bookmark.id));
      let next: Set<number> | undefined;
      for (const id of previous) {
        if (!ids.has(id)) {
          next ??= new Set(previous);
          next.delete(id);
        }
      }
      return next ?? previous;
    });
  }, []);

  const acceptQueue = useCallback((incoming: QueueEvent, accept: () => boolean = () => alive.current) => {
    if (!accept() || incoming.revision <= queueRevision.current) return;
    if ("jobs" in incoming) {
      queueRevision.current = incoming.revision;
      emitSpeed(incoming.bytesPerSecond);
      setQueue(incoming);
      return;
    }
    if (incoming.revision !== queueRevision.current + 1) {
      if (!gapFetching.current?.()) {
        gapFetching.current = accept;
        void desktop.queueSnapshot().then(value => { if (accept()) acceptQueue(value, accept); }).catch(() => undefined).finally(() => {
          if (gapFetching.current === accept) gapFetching.current = undefined;
        });
      }
      return;
    }
    queueRevision.current = incoming.revision;
    if (!("jobId" in incoming)) {
      emitSpeed(incoming.bytesPerSecond);
      return;
    }
    setQueue(previous => {
      const jobIndex = previous.jobs.findIndex(
        job => job.id === incoming.jobId && job.generation === incoming.generation,
      );
      if (jobIndex < 0) return previous;
      const job = previous.jobs[jobIndex];
      const fileIndex = job.files.findIndex(
        file => file.id === incoming.fileId && incoming.attempt >= file.attempt,
      );
      if (fileIndex < 0) return previous;
      const files = job.files.slice();
      files[fileIndex] = {
        ...files[fileIndex],
        status: "downloading",
        generation: incoming.generation,
        attempt: incoming.attempt,
        progress: incoming.progress,
        phase: incoming.phase,
        receivedBytes: incoming.receivedBytes,
        totalBytes: incoming.totalBytes,
        finalSizeBytes: incoming.finalSizeBytes,
      };
      const jobs = previous.jobs.slice();
      jobs[jobIndex] = { ...job, progress: incoming.jobProgress, files };
      return { ...previous, revision: incoming.revision, jobs };
    });
  }, [emitSpeed]);

  const subscribeChannels = useCallback((alive: () => boolean, epoch: number | undefined) => observeQueue({
    alive, epoch, queue: acceptQueue, bookmarks: applyBookmarks,
    failure: () => notify("Live updates disconnected. Reconnecting…", "warning"),
  }), [acceptQueue, applyBookmarks, notify]);

  const toggleSelected = useCallback((id: number) => toggleSetId(setSelected, id), []);
  const deselectBookmarks = useCallback(() => setSelected(prev => prev.size ? new Set() : prev), []);
  const toggleExpanded = useCallback((id: number) => toggleSetId(setExpanded, id), []);
  const clearExpanded = useCallback(() => setExpanded(prev => prev.size ? new Set() : prev), []);

  return {
    queue,
    acceptQueue,
    bookmarks,
    applyBookmarks,
    selected,
    toggleSelected,
    deselectBookmarks,
    expanded,
    toggleExpanded,
    clearExpanded,
    subscribeSpeed,
    getSpeed,
    subscribeChannels,
  };
}
