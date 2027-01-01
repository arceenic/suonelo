import { useEffect, useState, type RefObject } from "react";
import type { ExploreArtwork, ExploreArtworkVariant } from "./desktop";
import { loadArtworkImage } from "./artwork-image";

const slotCallbacks = new Map<HTMLElement, () => void>();
let sharedResizeObserver: ResizeObserver | null = null;
let sharedDensityQuery: MediaQueryList | null = null;
let windowListening = false;

function notifyAllSlots() {
  slotCallbacks.forEach(update => update());
}

function watchSharedDensity() {
  sharedDensityQuery?.removeEventListener("change", watchSharedDensity);
  notifyAllSlots();
  if (slotCallbacks.size === 0 || typeof window === "undefined") {
    sharedDensityQuery = null;
    return;
  }
  sharedDensityQuery = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
  sharedDensityQuery.addEventListener("change", watchSharedDensity);
}

function observeSlot(node: HTMLElement, update: () => void): () => void {
  slotCallbacks.set(node, update);
  if (!sharedResizeObserver) {
    sharedResizeObserver = new ResizeObserver(entries => {
      if (!entries?.length) {
        notifyAllSlots();
        return;
      }
      for (const entry of entries) {
        slotCallbacks.get(entry.target as HTMLElement)?.();
      }
    });
  }
  sharedResizeObserver.observe(node);
  if (!windowListening) {
    windowListening = true;
    window.addEventListener("resize", notifyAllSlots);
    watchSharedDensity();
  } else {
    update();
  }
  return () => {
    slotCallbacks.delete(node);
    sharedResizeObserver?.unobserve?.(node);
    if (slotCallbacks.size === 0) {
      sharedResizeObserver?.disconnect();
      sharedResizeObserver = null;
      sharedDensityQuery?.removeEventListener("change", watchSharedDensity);
      sharedDensityQuery = null;
      if (windowListening) {
        windowListening = false;
        window.removeEventListener("resize", notifyAllSlots);
      }
    }
  };
}

export function selectArtworkVariant(artwork: ExploreArtwork | null | undefined, cssWidth: number, density: number): ExploreArtworkVariant | undefined {
  if (!artwork?.variants.length) return;
  const required = Math.max(1, cssWidth) * Math.min(2, Math.max(0.1, density || 1));
  return artwork.variants.find(variant => variant.width >= required) ?? artwork.variants.at(-1);
}

export function useArtworkSlot(ref: RefObject<HTMLElement | null>, artwork: ExploreArtwork | null | undefined, owner: string, enabled = true) {
  const [slot, setSlot] = useState({ width: 0, density: 1 });
  const [loaded, setLoaded] = useState<{ owner: string; url: string }>();
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState<{ key: string; count: number }>({ key: "", count: 0 });
  const scope = artwork?.variants[0]?.url.split("/").slice(0, 4).join("/");
  const identity = `${owner}:${scope ?? ""}`;
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const update = () => setSlot(previous => {
      const width = node.clientWidth, density = window.devicePixelRatio || 1;
      return previous.width === width && previous.density === density ? previous : { width, density };
    });
    return observeSlot(node, update);
  }, [ref]);
  const selected = enabled && slot.width > 0 ? selectArtworkVariant(artwork, slot.width, slot.density) : undefined;
  const image = enabled && artwork && loaded?.owner === identity ? loaded.url : undefined;
  const attemptKey = `${identity}:${selected?.url ?? ""}`;
  const retryCount = retry.key === attemptKey ? retry.count : 0;
  useEffect(() => {
    if (retryCount === 0) setFailed(false);
    if (!enabled || !selected || selected.url === image || retryCount > 2) return;
    return loadArtworkImage(selected.url, url => setLoaded({ owner: identity, url }), () => setFailed(true));
  }, [enabled, selected?.url, image, identity, retryCount]);
  const onImageError = () => {
    if (!selected) return;
    setLoaded(previous => (previous?.owner === identity ? undefined : previous));
    setRetry(previous => {
      const count = previous.key === attemptKey ? previous.count + 1 : 1;
      if (count > 2) setFailed(true);
      return { key: attemptKey, count };
    });
  };
  return { image, failed, onImageError };
}
