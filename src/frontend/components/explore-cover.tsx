import { Disc3 } from "lucide-react";
import { memo, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { ExploreArtwork, ExploreItem } from "@/lib/desktop";
import { mountedArtworkObserver, nearArtworkObserver } from "@/lib/explore-observers";
import { exploreArtworkKey, type LoadExploreArtwork, type SubscribeExploreArtwork } from "@/lib/use-explore-artwork";
import { useArtworkSlot } from "@/lib/use-artwork-slot";

const noopSubscribe: SubscribeExploreArtwork = () => () => {};

export const CoverArt = memo(function CoverArt({
  item, artwork: explicitArtwork, getArtwork, subscribeArtwork, loadArtwork, hires = false,
}: {
  item: ExploreItem;
  artwork?: ExploreArtwork | null;
  getArtwork?: (key: string) => ExploreArtwork | null | undefined;
  subscribeArtwork?: SubscribeExploreArtwork;
  loadArtwork: LoadExploreArtwork;
  hires?: boolean;
}) {
  const ref = useRef<HTMLSpanElement>(null);
  const externallyManaged = explicitArtwork !== undefined || hires;
  const [near, setNear] = useState(externallyManaged);
  const [mounted, setMounted] = useState(true);
  const key = exploreArtworkKey(item.kind, item.id, hires);
  const subscribed = useSyncExternalStore(
    listener => (subscribeArtwork ? subscribeArtwork(key, listener) : noopSubscribe(key, listener)),
    () => (getArtwork ? getArtwork(key) : undefined),
    () => undefined,
  );
  const artwork = explicitArtwork !== undefined ? explicitArtwork : subscribed;
  const { image, failed, onImageError } = useArtworkSlot(ref, artwork, `${item.kind}:${item.id}:${hires}`, mounted || hires);

  useEffect(() => {
    if (externallyManaged) return;
    const node = ref.current;
    if (!node) return;
    const stopNear = nearArtworkObserver.observe(node, isNear => {
      setNear(isNear);
      loadArtwork(item.kind, item.id, hires, isNear);
    });
    const stopMount = mountedArtworkObserver.observe(node, isMounted => setMounted(isMounted));
    return () => {
      stopNear();
      stopMount();
      loadArtwork(item.kind, item.id, hires, false);
    };
  }, [externallyManaged, hires, item.id, item.kind, loadArtwork]);

  const isNear = externallyManaged || near;
  const loading = isNear && !image && artwork !== null && !failed;
  return (
    <span ref={ref} className="explore-cover-art" data-loading={loading || undefined} aria-hidden>
      {mounted && image ? <img src={image} alt="" decoding="async" onError={onImageError} /> : !loading && isNear ? <Disc3 /> : null}
    </span>
  );
});
