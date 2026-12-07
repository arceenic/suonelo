import { useCallback, useEffect, useRef } from "react";
import { desktop, type ExploreArtwork, type ExploreCategory, type ExploreItem, type ExploreItemKind } from "./desktop";
import type { useRequestActivity } from "./use-request-activity";

export const exploreArtworkKey = (kind: ExploreItemKind, id: string, hires = false) =>
  hires ? `${kind}:${id}:hires` : `${kind}:${id}`;
export type LoadExploreArtwork = (kind: ExploreItemKind, id: string, hires?: boolean, near?: boolean) => void;
export type SubscribeExploreArtwork = (key: string, listener: () => void) => () => void;

// Complete-set encoded bytes conservatively account ownership; they are not renderer RSS.
export const EXPLORE_ARTWORK_BYTES = 32 * 1024 * 1024;
export const EXPLORE_ARTWORK_ENTRIES = 160;
type Entry = { artwork: ExploreArtwork | null; bytes: number; failedAt?: number };

export function useExploreArtwork(epoch: number, enabled: boolean, activity: ReturnType<typeof useRequestActivity>) {
  const recent = useRef(new Map<string, Entry>());
  const near = useRef(new Set<string>());
  const warm = useRef(new Map<ExploreCategory, Set<string>>());
  const flights = useRef(new Map<string, object>());
  const timers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const listeners = useRef(new Map<string, Set<() => void>>());
  const scope = useRef({ epoch, enabled, generation: 0 });
  const notifyKey = (key: string) => {
    listeners.current.get(key)?.forEach(listener => listener());
  };
  const notifyAll = () => {
    listeners.current.forEach(group => group.forEach(listener => listener()));
  };
  const park = () => {
    scope.current.generation += 1;
    flights.current.clear();
    timers.current.forEach(clearTimeout); timers.current.clear();
  };
  if (scope.current.epoch !== epoch || scope.current.enabled !== enabled) {
    park(); recent.current.clear(); near.current.clear(); warm.current.clear();
    scope.current.epoch = epoch; scope.current.enabled = enabled;
  }
  useEffect(() => () => { park(); recent.current.clear(); }, []);

  const prune = () => {
    let bytes = 0;
    recent.current.forEach(entry => { bytes += entry.bytes; });
    const warmKeys = new Set([...warm.current.values()].flatMap(keys => [...keys]));
    const evicted: string[] = [];
    // Old recent entries go first, then warm roots under pressure; near cards win.
    for (const keepWarm of [true, false]) {
      for (const [key, entry] of recent.current) {
        if (bytes <= EXPLORE_ARTWORK_BYTES && recent.current.size <= EXPLORE_ARTWORK_ENTRIES) break;
        if (near.current.has(key) || (keepWarm && warmKeys.has(key))) continue;
        recent.current.delete(key); bytes -= entry.bytes; evicted.push(key);
      }
    }
    for (const key of evicted) notifyKey(key);
  };

  const loadArtwork: LoadExploreArtwork = useCallback((kind, id, hires = false, isNear = true) => {
    if (scope.current.epoch !== epoch || scope.current.enabled !== enabled) return;
    const key = exploreArtworkKey(kind, id, hires);
    if (!isNear) {
      near.current.delete(key);
      let removed = false;
      if (hires && recent.current.delete(key)) removed = true;
      const timer = timers.current.get(key); if (timer) clearTimeout(timer);
      timers.current.delete(key);
      if (timer || hires) flights.current.delete(key);
      prune(); if (removed) notifyKey(key); return;
    }
    near.current.add(key);
    const accept = activity.capture(), generation = scope.current.generation;
    if (!enabled || !accept()) return;
    const cached = recent.current.get(key);
    if (cached && (cached.artwork || Date.now() - (cached.failedAt ?? 0) < 5000)) {
      recent.current.delete(key); recent.current.set(key, cached); return;
    }
    if (flights.current.has(key)) return;
    const ticket = {};
    flights.current.set(key, ticket);
    const current = () => accept() && generation === scope.current.generation && flights.current.get(key) === ticket;
    const request = async (attempt: number): Promise<void> => {
      try {
        const artwork = await desktop.exploreArtwork(kind, id, hires);
        if (!current()) return;
        recent.current.delete(key);
        recent.current.set(key, { artwork, bytes: artwork?.variants.reduce((sum, variant) => sum + variant.encodedBytes, 0) ?? 0,
          failedAt: artwork ? undefined : Date.now() });
        prune(); notifyKey(key);
      } catch {
        if (!current()) return;
        if (attempt < 2 && near.current.has(key)) {
          const timer = setTimeout(() => {
            timers.current.delete(key);
            if (current()) void request(attempt + 1);
          }, attempt ? 1200 : 400);
          timers.current.set(key, timer);
          return;
        }
        recent.current.set(key, { artwork: null, bytes: 0, failedAt: Date.now() }); prune(); notifyKey(key);
      } finally {
        if (current() && !timers.current.has(key)) flights.current.delete(key);
      }
    };
    void request(0);
  }, [epoch, enabled, activity.activation]);

  const keepWarm = (category: ExploreCategory, items: ExploreItem[]) => {
    const keys = new Set(items.map(item => exploreArtworkKey(item.kind, item.id)));
    const previous = warm.current.get(category);
    if (previous?.size === keys.size && [...keys].every(key => previous.has(key))) return;
    warm.current.set(category, keys);
    prune();
  };
  const releaseDetail = () => {
    const removed: string[] = [];
    for (const key of [...recent.current.keys()]) if (key.endsWith(":hires")) { recent.current.delete(key); removed.push(key); }
    for (const key of [...near.current]) if (key.endsWith(":hires")) near.current.delete(key);
    for (const key of [...flights.current.keys()]) if (key.endsWith(":hires")) flights.current.delete(key);
    for (const [key, timer] of [...timers.current]) if (key.endsWith(":hires")) { clearTimeout(timer); timers.current.delete(key); }
    for (const key of removed) notifyKey(key);
  };
  const retainCategory = (active: ExploreCategory) => {
    for (const category of [...warm.current.keys()]) {
      if (category !== active) warm.current.delete(category);
    }
    near.current.clear();
    prune();
    notifyAll();
  };
  const subscribeArtwork: SubscribeExploreArtwork = useCallback((key, listener) => {
    let group = listeners.current.get(key);
    if (!group) { group = new Set(); listeners.current.set(key, group); }
    group.add(listener);
    return () => {
      group.delete(listener);
      if (group.size === 0) listeners.current.delete(key);
    };
  }, []);
  const getArtwork = useCallback((key: string) => recent.current.get(key)?.artwork, []);
  return { getArtwork, subscribeArtwork, loadArtwork, keepWarm, retainCategory, releaseDetail, park };
}
