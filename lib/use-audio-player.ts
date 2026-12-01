import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import type { Notify } from "@/components/toast";
import { desktop, errorMessage, type AudioDeviceDto, type PlayerEvent, type PlayerSnapshot } from "./desktop";

const initialSnapshot: PlayerSnapshot = {
  state: "idle", queue: [], index: 0, positionMs: 0, durationMs: 0, volume: 0.7, device: null, bitPerfectRequested: false,
  signalPath: { mode: "shared", pcmBitrateKbps: null, bitDepth: null, sampleRate: null, fallbackReason: null }, error: null,
};

let currentSnapshot: PlayerSnapshot = initialSnapshot;
let currentPositionMs = 0, currentOpen = false, lastNonZeroVolume = 0.7, latestSeekSeq = 0, inFlightSeeks = 0, subscribed = false;
let volumeInFlight = false, pendingVolume: { value: number; persist: boolean } | null = null;
let currentLaunchFocus: HTMLElement | null = null, activeNotify: Notify | undefined, lastReportedError: string | null = null;
const snapshotListeners = new Set<() => void>(), positionListeners = new Set<() => void>();
const noopSubscribe = () => () => {}, zeroPosition = () => 0, alwaysFalse = () => false;
const emit = (set: Set<() => void>) => { for (const fn of set) fn(); };
const subscribeTo = (set: Set<() => void>) => (fn: () => void) => { set.add(fn); return () => { set.delete(fn); }; };
const subscribeSnapshot = subscribeTo(snapshotListeners), subscribePosition = subscribeTo(positionListeners);

function applySnapshot(next: PlayerSnapshot | null | undefined, syncPosition = true) {
  if (!next) return;
  const preserveVolume = volumeInFlight || pendingVolume !== null;
  currentSnapshot = preserveVolume ? { ...next, volume: currentSnapshot.volume } : next;
  if (!preserveVolume && next.volume > 0) lastNonZeroVolume = next.volume;
  if (next.state === "playing" || next.state === "paused" || next.state === "loading") currentOpen = true;
  else if (next.state === "idle" && next.queue.length === 0) currentOpen = false;
  if (syncPosition && inFlightSeeks === 0 && currentPositionMs !== next.positionMs) {
    currentPositionMs = next.positionMs;
    emit(positionListeners);
  }
  if (next.state === "error" && next.error && next.error !== lastReportedError) {
    lastReportedError = next.error; activeNotify?.(next.error, "error");
  } else if (next.state !== "error") lastReportedError = null;
  emit(snapshotListeners);
}

function handleEvent(event: PlayerEvent) {
  if (event.kind === "tick") {
    if (inFlightSeeks > 0) return;
    if (currentPositionMs !== event.data.positionMs) { currentPositionMs = event.data.positionMs; emit(positionListeners); }
    return;
  }
  applySnapshot(event.data, true);
}

async function flushVolumeQueue(): Promise<PlayerSnapshot | null> {
  if (volumeInFlight) return null;
  let lastSnap: PlayerSnapshot | null = null;
  volumeInFlight = true;
  try {
    while (pendingVolume !== null) {
      const next = pendingVolume;
      pendingVolume = null;
      lastSnap = await desktop.playerSetVolume(next.value, next.persist);
    }
  } catch (error) {
    activeNotify?.(errorMessage(error), "error");
  } finally {
    volumeInFlight = false;
  }
  return lastSnap;
}

const getSnapshot = () => currentSnapshot, getOpen = () => currentOpen;
const getPositionMs = () => currentPositionMs, getRestartThreshold = () => currentPositionMs >= 3000;

export function usePositionMs(enabled = true): number {
  return useSyncExternalStore(enabled ? subscribePosition : noopSubscribe, enabled ? getPositionMs : zeroPosition, zeroPosition);
}

export function useRestartThreshold(enabled = true): boolean {
  return useSyncExternalStore(enabled ? subscribePosition : noopSubscribe, enabled ? getRestartThreshold : alwaysFalse, alwaysFalse);
}

export function formatTimeMs(ms: number): string {
  const secs = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, "0")}`;
}

export function useAudioPlayer(notify?: Notify) {
  const snapshot = useSyncExternalStore(subscribeSnapshot, getSnapshot, getSnapshot);
  const open = useSyncExternalStore(subscribeSnapshot, getOpen, getOpen);
  const [devices, setDevices] = useState<AudioDeviceDto[]>([]);

  useEffect(() => {
    activeNotify = notify;
    return () => { if (activeNotify === notify) activeNotify = undefined; };
  }, [notify]);

  const refreshDevices = useCallback(async () => {
    try {
      const list = await desktop.playerListDevices();
      if (Array.isArray(list)) { setDevices(list); return list; }
      return [];
    } catch { return []; }
  }, []);

  useEffect(() => {
    void refreshDevices();
    if (subscribed) return;
    subscribed = true;
    void desktop.subscribePlayer(handleEvent).then(s => applySnapshot(s, true)).catch(() => { subscribed = false; });
  }, [refreshDevices]);

  const runAction = useCallback(async (action: () => Promise<PlayerSnapshot>) => {
    try { const next = await action(); applySnapshot(next, true); return next; }
    catch (error) { activeNotify?.(errorMessage(error), "error"); return null; }
  }, []);

  const playReleaseTrack = useCallback(async (jobId: number, fileId: number, trigger?: HTMLElement | null) => {
    currentLaunchFocus = trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    const next = await runAction(() => desktop.playerPlayReleaseTrack(jobId, fileId));
    if (next && !currentOpen) { currentOpen = true; emit(snapshotListeners); }
    return next;
  }, [runAction]);

  const togglePause = useCallback(() => runAction(() => desktop.playerTogglePause()), [runAction]);
  const next = useCallback(() => runAction(() => desktop.playerNext()), [runAction]);
  const previous = useCallback(() => runAction(() => desktop.playerPrevious()), [runAction]);
  const stop = useCallback(async () => {
    currentOpen = false; emit(snapshotListeners);
    const snap = await runAction(() => desktop.playerStop());
    if (snap) { currentOpen = false; emit(snapshotListeners); }
    return snap;
  }, [runAction]);

  const seek = useCallback(async (ms: number) => {
    const seq = ++latestSeekSeq, max = currentSnapshot.durationMs;
    const clamped = Math.round(max > 0 ? Math.min(max, Math.max(0, ms)) : Math.max(0, ms));
    inFlightSeeks += 1;
    currentPositionMs = clamped; emit(positionListeners);
    try {
      const snap = await desktop.playerSeek(clamped);
      inFlightSeeks = Math.max(0, inFlightSeeks - 1);
      applySnapshot(snap, seq === latestSeekSeq);
      return snap;
    } catch (error) {
      inFlightSeeks = Math.max(0, inFlightSeeks - 1);
      activeNotify?.(errorMessage(error), "error");
      return null;
    }
  }, []);

  const setVolume = useCallback((vol: number, persist = true) => {
    const clamped = Math.min(1, Math.max(0, vol));
    if (clamped > 0) lastNonZeroVolume = clamped;
    currentSnapshot = { ...currentSnapshot, volume: clamped }; emit(snapshotListeners);
    pendingVolume = { value: clamped, persist: Boolean(pendingVolume?.persist || persist) };
    return flushVolumeQueue();
  }, []);

  const toggleMute = useCallback(() => setVolume(currentSnapshot.volume > 0 ? 0 : lastNonZeroVolume, true), [setVolume]);
  const setOutput = useCallback((device: string | null, bitPerfect: boolean) =>
    runAction(() => desktop.playerSetOutput(device, bitPerfect)), [runAction]);

  return {
    snapshot, open, launchFocus: currentLaunchFocus, devices, refreshDevices,
    playReleaseTrack, togglePause, seek, next, previous, stop, setVolume, toggleMute, setOutput,
  };
}
