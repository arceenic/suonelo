import { useCallback, useEffect, useRef, useState } from "react";
import { desktop, type ExploreItemKind } from "./desktop";
import type { useRequestActivity } from "./use-request-activity";

export const exploreArtworkKey = (kind: ExploreItemKind, id: string, hires = false) =>
  hires ? `${kind}:${id}:hires` : `${kind}:${id}`;

export function useExploreArtwork(epoch: number, enabled: boolean, activity: ReturnType<typeof useRequestActivity>) {
  const [artwork, setArtwork] = useState<Record<string, string | null>>({});
  const cached = useRef<Record<string, string | null>>({});
  const inFlight = useRef(new Set<string>());
  useEffect(() => { cached.current = {}; inFlight.current.clear(); setArtwork({}); }, [epoch, enabled]);
  const loadArtwork = useCallback((kind: ExploreItemKind, id: string, hires = false) => {
    const accept = activity.capture();
    if (!accept()) return;
    const key = exploreArtworkKey(kind, id, hires);
    if (key in cached.current || inFlight.current.has(key)) return;
    inFlight.current.add(key);
    void desktop.exploreArtwork(kind, id, hires).then(url => {
      if (!accept()) return;
      cached.current[key] = url;
      setArtwork(previous => (previous[key] === url ? previous : { ...previous, [key]: url }));
    }).catch(() => {
      if (!accept()) return;
      cached.current[key] = null;
      setArtwork(previous => (key in previous ? previous : { ...previous, [key]: null }));
    }).finally(() => { if (accept()) inFlight.current.delete(key); });
  }, [epoch, enabled, activity.activation]);
  return { artwork, loadArtwork, park: () => inFlight.current.clear() };
}
