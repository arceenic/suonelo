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
  const [near, setNear] = useState(hires);
  const [mounted, setMounted] = useState(true);
  const key = exploreArtworkKey(item.kind, item.id, hires);
  const subscribed = useSyncExternalStore(
    listener => (subscribeArtwork ? subscribeArtwork(key, listener) : noopSubscribe(key, listener)),
    () => (getArtwork ? getArtwork(key) : undefined),
    () => undefined,
  );
  const artwork = explicitArtwork !== undefined ? explicitArtwork : subscribed;
  const { image, failed } = useArtworkSlot(ref, artwork, `${item.kind}:${item.id}:${hires}`, mounted || hires);

  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const stopNear = nearArtworkObserver.observe(node, isNear => {
      setNear(isNear);
      loadArtwork(item.kind, item.id, hires, isNear);
    });
    const stopMount = hires
      ? undefined
      : mountedArtworkObserver.observe(node, isMounted => setMounted(isMounted));
    return () => {
      stopNear();
      stopMount?.();
      loadArtwork(item.kind, item.id, hires, false);
    };
  }, [hires, item.id, item.kind, loadArtwork]);

  const loading = near && !image && artwork !== null && !failed;
  return (
    <span ref={ref} className="explore-cover-art" data-loading={loading || undefined} aria-hidden>
      {mounted && image ? <img src={image} alt="" loading="lazy" decoding="async" /> : !loading && near ? <Disc3 /> : null}
    </span>
  );
});
