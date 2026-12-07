import { useEffect, useState, type RefObject } from "react";
import type { ExploreArtwork, ExploreArtworkVariant } from "./desktop";
import { loadArtworkImage } from "./artwork-image";

export function selectArtworkVariant(artwork: ExploreArtwork | null | undefined, cssWidth: number, density: number): ExploreArtworkVariant | undefined {
  if (!artwork?.variants.length) return;
  const required = Math.max(1, cssWidth) * Math.min(2, Math.max(0.1, density || 1));
  return artwork.variants.find(variant => variant.width >= required) ?? artwork.variants.at(-1);
}

export function useArtworkSlot(ref: RefObject<HTMLElement | null>, artwork: ExploreArtwork | null | undefined, owner: string) {
  const [slot, setSlot] = useState({ width: 0, density: 1 });
  const [loaded, setLoaded] = useState<{ owner: string; url: string }>();
  const [failed, setFailed] = useState(false);
  const scope = artwork?.variants[0]?.url.split("/").slice(0, 4).join("/");
  const identity = `${owner}:${scope ?? ""}`;
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const update = () => setSlot(previous => {
      const width = node.clientWidth, density = window.devicePixelRatio || 1;
      return previous.width === width && previous.density === density ? previous : { width, density };
    });
    const observer = new ResizeObserver(update);
    observer.observe(node);
    let densityQuery: MediaQueryList;
    const watchDensity = () => {
      densityQuery?.removeEventListener("change", watchDensity);
      update();
      densityQuery = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
      densityQuery.addEventListener("change", watchDensity);
    };
    watchDensity();
    window.addEventListener("resize", update);
    return () => {
      observer.disconnect(); densityQuery.removeEventListener("change", watchDensity);
      window.removeEventListener("resize", update);
    };
  }, [ref]);
  const selected = slot.width > 0 ? selectArtworkVariant(artwork, slot.width, slot.density) : undefined;
  const image = artwork && loaded?.owner === identity ? loaded.url : undefined;
  useEffect(() => {
    setFailed(false);
    if (!selected || selected.url === image) return;
    return loadArtworkImage(selected.url, url => setLoaded({ owner: identity, url }), () => setFailed(true));
  }, [selected?.url, image, identity]);
  return { image, failed };
}
