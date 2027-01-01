import { useCallback, useEffect, useSyncExternalStore } from "react";
import type { Notify } from "@/components/toast";
import { desktop, errorCode, errorMessage, type AudioDeviceDto, type PlayerEvent, type PlayerNotice, type PlayerSnapshot, type PlayerTrackIdentity } from "./desktop";
import { observeActivity } from "./application-activity";

const unknownClock = { quality: "unknown" as const, sourceFrame: null, sourceSampleRate: null,
  submittedFrames: null, renderedFrames: null, downstreamQueueFrames: null, converterDelayFrames: null };
const initialSnapshot: PlayerSnapshot = {
  revision: 0, commandId: 0, generation: 0, track: null, clock: unknownClock,
  state: "idle", queue: [], index: 0, positionMs: 0, durationMs: 0, volume: 0.7, device: null, bitPerfectRequested: false,
  signalPath: { mode: "shared", source: null, session: null, pcmBitrateKbps: null, bitDepth: null, sampleRate: null, fallbackReason: null }, error: null,
};

let currentSnapshot: PlayerSnapshot = initialSnapshot;
let currentDevices: AudioDeviceDto[] = [];
let currentPositionMs = 0, currentOpen = false, lastNonZeroVolume = 0.7, latestSeekSeq = 0, seekPending = false, subscribed = false;
let latestActionSeq = 0, actionPending = false;
let volumeInFlight = false, pendingVolume: { value: number; persist: boolean } | null = null;
let currentLaunchFocus: HTMLElement | null = null, activeNotify: Notify | undefined, lastReportedError: string | null = null;
let lastNoticeId = 0, lastNoticeKey: string | null = null, pendingBackgroundNotice: PlayerNotice | null = null;
let playerUiActive = false;
const snapshotListeners = new Set<() => void>(), positionListeners = new Set<() => void>(), devicesListeners = new Set<() => void>();
const noopSubscribe = () => () => {}, zeroPosition = () => 0, alwaysFalse = () => false;
const emit = (set: Set<() => void>) => { for (const fn of set) fn(); };
const subscribeTo = (set: Set<() => void>) => (fn: () => void) => { set.add(fn); return () => { set.delete(fn); }; };
const subscribeSnapshot = subscribeTo(snapshotListeners), subscribePosition = subscribeTo(positionListeners), subscribeDevices = subscribeTo(devicesListeners);

function setDevicesList(next: AudioDeviceDto[]) {
  currentDevices = next;
  emit(devicesListeners);
}

function deliverNotice(notice: PlayerNotice, snap: PlayerSnapshot) {
  if (notice.id === lastNoticeId) return;
  if (notice.kind === "fallback_shared" && snap.signalPath.session?.access === "exclusive") return;
  if (notice.dedupeKey === lastNoticeKey) return;
  lastNoticeId = notice.id;
  lastNoticeKey = notice.dedupeKey;
  activeNotify?.(notice.message, "info");
}

function flushPendingNotice() {
  if (!pendingBackgroundNotice || !playerUiActive) return;
  const next = pendingBackgroundNotice;
  pendingBackgroundNotice = null;
  deliverNotice(next, currentSnapshot);
}

function sameTrack(a: PlayerTrackIdentity | null, b: PlayerTrackIdentity | null) {
  return a?.jobId === b?.jobId && a?.fileId === b?.fileId;
}

function applySnapshot(next: PlayerSnapshot | null | undefined, syncPosition = true) {
  if (!next || next.revision < currentSnapshot.revision || next.generation < currentSnapshot.generation || next.commandId < currentSnapshot.commandId) return;
  if (next.generation === currentSnapshot.generation && !sameTrack(next.track, currentSnapshot.track)) return;
  if (!sameTrack(next.track, currentSnapshot.track)) {
    latestSeekSeq += 1;
    seekPending = false;
  }
  const prevDeviceId = currentSnapshot.signalPath.session?.deviceId ?? null;
  const nextDeviceId = next.signalPath.session?.deviceId ?? null;
  if (next.signalPath.session?.access === "exclusive" || (nextDeviceId !== null && nextDeviceId !== prevDeviceId)) {
    lastNoticeKey = null;
  }
  const preserveVolume = volumeInFlight || pendingVolume !== null;
  currentSnapshot = preserveVolume ? { ...next, volume: currentSnapshot.volume } : next;
  if (!preserveVolume && next.volume > 0) lastNonZeroVolume = next.volume;
  if (next.state === "playing" || next.state === "paused" || next.state === "loading") currentOpen = true;
  else if (next.state === "idle" && next.queue.length === 0) currentOpen = false;
  if (syncPosition && !seekPending && currentPositionMs !== next.positionMs) {
    currentPositionMs = next.positionMs;
    emit(positionListeners);
  }
  if ((next.state === "error" || next.state === "paused") && next.error && next.error !== lastReportedError) {
    lastReportedError = next.error; activeNotify?.(next.error, "error");
  } else if (!next.error) lastReportedError = null;
  emit(snapshotListeners);
}

function handleEvent(event: PlayerEvent) {
  if (event.kind === "devicesChanged") {
    setDevicesList(event.data);
    return;
  }
  if (event.kind === "notice") {
    if (playerUiActive) deliverNotice(event.data, currentSnapshot);
    else pendingBackgroundNotice = event.data;
    return;
  }
  if (!playerUiActive) return;
  if (event.kind === "tick") {
    if (seekPending || actionPending || event.data.generation !== currentSnapshot.generation
      || event.data.commandId !== currentSnapshot.commandId || !sameTrack(event.data.track, currentSnapshot.track)) return;
    const position = Math.max(currentPositionMs, event.data.positionMs);
    if (currentPositionMs !== position) { currentPositionMs = position; emit(positionListeners); }
    return;
  }
  if (event.kind === "snapshot") {
    applySnapshot(event.data, true);
  }
}

async function flushVolumeQueue(): Promise<PlayerSnapshot | null> {
  if (volumeInFlight) return null;
  let lastSnap: PlayerSnapshot | null = null;
  volumeInFlight = true;
  try {
    while (pendingVolume !== null) {
      const next = pendingVolume;
      pendingVolume = null;
      if (next.persist) {
        lastSnap = await desktop.playerSetVolume(next.value, true);
        applySnapshot(lastSnap, false);
      } else {
        // The acknowledgement contains no queue and cannot replace transport state.
        await desktop.playerSetTransientVolume(next.value);
      }
    }
  } catch (error) {
    activeNotify?.(errorMessage(error), "error");
  } finally {
    volumeInFlight = false;
  }
  return lastSnap;
}

const getSnapshot = () => currentSnapshot, getOpen = () => currentOpen, getDevices = () => currentDevices;
const getPositionMs = () => currentPositionMs, getRestartThreshold = () => currentPositionMs >= 3000;

export function usePositionMs(enabled = true): number {
  return useSyncExternalStore(enabled ? subscribePosition : noopSubscribe, enabled ? getPositionMs : zeroPosition, zeroPosition);
}

export function usePositionSelector<T>(selector: (positionMs: number) => T, fallback: T, enabled = true): T {
  return useSyncExternalStore(
    enabled ? subscribePosition : noopSubscribe,
    () => (enabled ? selector(currentPositionMs) : fallback),
    () => fallback,
  );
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
  const devices = useSyncExternalStore(subscribeDevices, getDevices, getDevices);

  useEffect(() => {
    activeNotify = notify;
    return () => { if (activeNotify === notify) activeNotify = undefined; };
  }, [notify]);

  const refreshDevices = useCallback(async () => {
    try {
      const list = await desktop.playerListDevices();
      if (Array.isArray(list)) { setDevicesList(list); return list; }
      return [];
    } catch { return []; }
  }, []);

  useEffect(() => {
    let alive = true, revision = 0;
    const stop = observeActivity(activity => {
      const ticket = ++revision;
      playerUiActive = activity.active;
      if (!activity.active) {
        latestActionSeq += 1; latestSeekSeq += 1;
        seekPending = false; actionPending = false;
        return;
      }
      const accept = () => alive && playerUiActive && revision === ticket;
      void desktop.playerListDevices().then(list => { if (accept() && Array.isArray(list)) setDevicesList(list); }).catch(() => {});
      if (!subscribed) {
        subscribed = true;
        // This generic subscription remains renderer-owned across visibility changes.
        void desktop.subscribePlayer(event => handleEvent(event))
          .then(value => { if (accept()) { applySnapshot(value, true); flushPendingNotice(); } }).catch(() => { subscribed = false; });
      } else {
        void desktop.playerSnapshot().then(value => { if (accept()) { applySnapshot(value, true); flushPendingNotice(); } }).catch(() => {});
      }
    });
    return () => {
      alive = false; revision += 1; playerUiActive = false;
      latestActionSeq += 1; latestSeekSeq += 1; seekPending = false; actionPending = false;
      stop();
    };
  }, [refreshDevices]);

  const runAction = useCallback(async (action: () => Promise<PlayerSnapshot>) => {
    const seq = ++latestActionSeq;
    latestSeekSeq += 1; seekPending = false;
    actionPending = true;
    try { const next = await action(); if (seq !== latestActionSeq) return null; applySnapshot(next, true); return next; }
    catch (error) {
      if (seq === latestActionSeq && errorCode(error) !== "player_superseded") activeNotify?.(errorMessage(error), "error");
      return null;
    }
    finally { if (seq === latestActionSeq) actionPending = false; }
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
    seekPending = true;
    currentPositionMs = clamped; emit(positionListeners);
    try {
      const snap = await desktop.playerSeek(clamped);
      if (seq === latestSeekSeq) seekPending = false;
      if (seq === latestSeekSeq) applySnapshot(snap, true);
      return snap;
    } catch (error) {
      if (seq === latestSeekSeq) seekPending = false;
      if (seq === latestSeekSeq && errorCode(error) !== "player_superseded") activeNotify?.(errorMessage(error), "error");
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
