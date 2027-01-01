import { useCallback, useEffect, useRef } from "react";
import { desktop, type ExploreArtwork, type ExploreCategory, type ExploreItem, type ExploreItemKind } from "./desktop";
import type { useRequestActivity } from "./use-request-activity";

export const exploreArtworkKey = (kind: ExploreItemKind, id: string, hires = false) =>
  hires ? `${kind}:${id}:hires` : `${kind}:${id}`;
export type LoadExploreArtwork = (kind: ExploreItemKind, id: string, hires?: boolean, near?: boolean) => void;
export type SubscribeExploreArtwork = (key: string, listener: () => void) => () => void;

// Complete-set encoded bytes conservatively account ownership; they are not renderer RSS.
const EXPLORE_ARTWORK_BYTES = 32 * 1024 * 1024;
const EXPLORE_ARTWORK_ENTRIES = 160;
type Entry = { artwork: ExploreArtwork | null; bytes: number; failedAt?: number };

interface ArtworkStore {
  recent: Map<string, Entry>;
  near: Set<string>;
  warm: Map<ExploreCategory, Set<string>>;
  flights: Map<string, object>;
  timers: Map<string, ReturnType<typeof setTimeout>>;
  listeners: Map<string, Set<() => void>>;
  scope: { epoch: number; enabled: boolean; generation: number };
}

function createArtworkStore(epoch: number, enabled: boolean): ArtworkStore {
  return {
    recent: new Map(),
    near: new Set(),
    warm: new Map(),
    flights: new Map(),
    timers: new Map(),
    listeners: new Map(),
    scope: { epoch, enabled, generation: 0 },
  };
}

export function useExploreArtwork(epoch: number, enabled: boolean, activity: ReturnType<typeof useRequestActivity>) {
  const storeRef = useRef<ArtworkStore | null>(null);
  const store = storeRef.current ??= createArtworkStore(epoch, enabled);
  const { recent, near, warm, flights, timers, listeners, scope } = store;

  const notifyKey = (key: string) => {
    listeners.get(key)?.forEach(listener => listener());
  };
  const notifyAll = () => {
    listeners.forEach(group => group.forEach(listener => listener()));
  };
  const park = useCallback(() => {
    scope.generation += 1;
    flights.clear();
    timers.forEach(clearTimeout); timers.clear();
  }, [flights, scope, timers]);

  if (scope.epoch !== epoch || scope.enabled !== enabled) {
    park(); recent.clear(); near.clear(); warm.clear();
    scope.epoch = epoch; scope.enabled = enabled;
  }
  useEffect(() => () => { park(); recent.clear(); }, [park, recent]);

  const prune = useCallback(() => {
    let bytes = 0;
    recent.forEach(entry => { bytes += entry.bytes; });
    if (bytes <= EXPLORE_ARTWORK_BYTES && recent.size <= EXPLORE_ARTWORK_ENTRIES) return;
    const warmKeys = new Set<string>();
    for (const keys of warm.values()) for (const key of keys) warmKeys.add(key);
    const evicted: string[] = [];
    // Old recent entries go first, then warm roots under pressure; near cards win.
    for (const keepWarm of [true, false]) {
      for (const [key, entry] of recent) {
        if (bytes <= EXPLORE_ARTWORK_BYTES && recent.size <= EXPLORE_ARTWORK_ENTRIES) break;
        if (near.has(key) || (keepWarm && warmKeys.has(key))) continue;
        recent.delete(key); bytes -= entry.bytes; evicted.push(key);
      }
    }
    for (const key of evicted) notifyKey(key);
  }, [near, recent, warm]);

  const loadArtwork: LoadExploreArtwork = useCallback((kind, id, hires = false, isNear = true) => {
    if (scope.epoch !== epoch || scope.enabled !== enabled) return;
    const key = exploreArtworkKey(kind, id, hires);
    if (!isNear) {
      near.delete(key);
      const removed = hires && recent.delete(key);
      const timer = timers.get(key); if (timer) clearTimeout(timer);
      timers.delete(key);
      if (timer || hires) flights.delete(key);
      prune(); if (removed) notifyKey(key); return;
    }
    near.add(key);
    const accept = activity.capture(), generation = scope.generation;
    if (!enabled || !accept()) return;
    const cached = recent.get(key);
    if (cached && (cached.artwork || Date.now() - (cached.failedAt ?? 0) < 5000)) {
      recent.delete(key); recent.set(key, cached); return;
    }
    if (flights.has(key)) return;
    const ticket = {};
    flights.set(key, ticket);
    const current = () => accept() && generation === scope.generation && flights.get(key) === ticket;
    const request = async (attempt: number): Promise<void> => {
      try {
        const artwork = await desktop.exploreArtwork(kind, id, hires);
        if (!current()) return;
        recent.delete(key);
        recent.set(key, {
          artwork,
          bytes: artwork?.variants.reduce((sum, variant) => sum + variant.encodedBytes, 0) ?? 0,
          failedAt: artwork ? undefined : Date.now(),
        });
        prune(); notifyKey(key);
      } catch {
        if (!current()) return;
        if (attempt < 2 && near.has(key)) {
          const timer = setTimeout(() => {
            timers.delete(key);
            if (current()) void request(attempt + 1);
          }, attempt ? 1200 : 400);
          timers.set(key, timer);
          return;
        }
        recent.set(key, { artwork: null, bytes: 0, failedAt: Date.now() }); prune(); notifyKey(key);
      } finally {
        if (current() && !timers.has(key)) flights.delete(key);
      }
    };
    void request(0);
  }, [epoch, enabled, activity.activation, flights, near, prune, recent, scope, timers]);

  const keepWarm = useCallback((category: ExploreCategory, items: ExploreItem[]) => {
    const keys = new Set(items.map(item => exploreArtworkKey(item.kind, item.id)));
    const previous = warm.get(category);
    if (previous?.size === keys.size && [...keys].every(key => previous.has(key))) return;
    warm.set(category, keys);
    prune();
  }, [prune, warm]);

  const releaseDetail = useCallback(() => {
    const removed: string[] = [];
    for (const key of [...recent.keys()]) if (key.endsWith(":hires")) { recent.delete(key); removed.push(key); }
    for (const key of [...near]) if (key.endsWith(":hires")) near.delete(key);
    for (const key of [...flights.keys()]) if (key.endsWith(":hires")) flights.delete(key);
    for (const [key, timer] of [...timers]) if (key.endsWith(":hires")) { clearTimeout(timer); timers.delete(key); }
    for (const key of removed) notifyKey(key);
  }, [flights, near, recent, timers]);

  const retainCategory = useCallback((active: ExploreCategory) => {
    for (const category of [...warm.keys()]) {
      if (category !== active) warm.delete(category);
    }
    near.clear();
    prune();
    notifyAll();
  }, [near, prune, warm]);

  const subscribeArtwork: SubscribeExploreArtwork = useCallback((key, listener) => {
    let group = listeners.get(key);
    if (!group) { group = new Set(); listeners.set(key, group); }
    group.add(listener);
    return () => {
      group.delete(listener);
      if (group.size === 0) listeners.delete(key);
    };
  }, [listeners]);

  const getArtwork = useCallback((key: string) => recent.get(key)?.artwork, [recent]);
  return { getArtwork, subscribeArtwork, loadArtwork, keepWarm, retainCategory, releaseDetail, park };
}
