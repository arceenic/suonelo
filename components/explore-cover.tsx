import { Disc3 } from "lucide-react";
import { useEffect, useRef } from "react";
import type { ExploreArtwork, ExploreItem } from "@/lib/desktop";
import type { LoadExploreArtwork } from "@/lib/use-explore-artwork";
import { useArtworkSlot } from "@/lib/use-artwork-slot";

export function CoverArt({ item, artwork, loadArtwork, hires = false }: {
  item: ExploreItem;
  artwork?: ExploreArtwork | null;
  loadArtwork: LoadExploreArtwork;
  hires?: boolean;
}) {
  const ref = useRef<HTMLSpanElement>(null);
  const { image, failed } = useArtworkSlot(ref, artwork, `${item.kind}:${item.id}:${hires}`);
  useEffect(() => {
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) loadArtwork(item.kind, item.id, hires, entry.isIntersecting);
    }, { rootMargin: "160px" });
    if (ref.current) observer.observe(ref.current);
    return () => { observer.disconnect(); loadArtwork(item.kind, item.id, hires, false); };
  }, [hires, item.id, item.kind, loadArtwork]);
  const loading = !image && artwork !== null && !failed;
  return (
    <span ref={ref} className="explore-cover-art" data-loading={loading || undefined} aria-hidden>
      {image ? <img src={image} alt="" loading="lazy" decoding="async" /> : !loading ? <Disc3 /> : null}
    </span>
  );
}
