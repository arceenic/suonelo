import { Download, RotateCw } from "lucide-react";
import { memo, useCallback, useEffect, useRef, type RefObject } from "react";
import type { Account, ExploreCategory, ExploreItem } from "@/lib/desktop";
import { exploreCategories, exploreKey, useExplore } from "@/lib/use-explore";
import { CoverArt } from "./explore-cover";
import { ExploreTracks } from "./explore-detail";
import type { LoadExploreArtwork, SubscribeExploreArtwork } from "@/lib/use-explore-artwork";
import type { Notify } from "./toast";
import { GenreFilter } from "./ui/genre-filter";
import { MovingChoices } from "./ui/moving-choices";
import { Button } from "./ui/primitives";

type GetExploreArtwork = (key: string) => import("@/lib/desktop").ExploreArtwork | null | undefined;

const CoverDownload = memo(function CoverDownload({
  item, getArtwork, subscribeArtwork, loadArtwork, disabled, onDownload,
}: {
  item: ExploreItem; getArtwork: GetExploreArtwork; subscribeArtwork: SubscribeExploreArtwork;
  loadArtwork: LoadExploreArtwork; disabled: boolean; onDownload: (item: ExploreItem) => void;
}) {
  return (
    <Button className="explore-cover search-art"
      aria-label={`Download ${item.title}`} disabled={disabled} onClick={() => onDownload(item)}>
      <CoverArt item={item} getArtwork={getArtwork} subscribeArtwork={subscribeArtwork} loadArtwork={loadArtwork} />
      <span className="explore-cover-action" aria-hidden><Download className="icon" /></span>
    </Button>
  );
});

const PlaylistCard = memo(function PlaylistCard({
  item, getArtwork, subscribeArtwork, loadArtwork, onOpen, onDownload, submitting,
}: {
  item: ExploreItem; getArtwork: GetExploreArtwork; subscribeArtwork: SubscribeExploreArtwork;
  loadArtwork: LoadExploreArtwork; onOpen: (item: ExploreItem) => void; onDownload: (item: ExploreItem) => void; submitting: boolean;
}) {
  const tracks = item.trackCount == null ? "" : `${item.trackCount} ${item.trackCount === 1 ? "track" : "tracks"}`;
  const minutes = item.duration == null ? "" : `${Math.round(item.duration / 60)} minutes`;
  const ariaLabel = [item.title, tracks, minutes].filter(Boolean).join(", ");
  return (
    <article className="playlist-card">
      <CoverArt item={item} getArtwork={getArtwork} subscribeArtwork={subscribeArtwork} loadArtwork={loadArtwork} />
      <div className="playlist-card-scrim" aria-hidden="true" />
      <button type="button" className="playlist-card-trigger" aria-label={ariaLabel}
        data-feature-id={item.id} onClick={() => onOpen(item)} />
      <div className="playlist-card-overlay">
        <div className="playlist-card-row">
          <div className="playlist-card-meta">
            <strong className="playlist-card-title" title={item.title}>{item.title}</strong>
            {(tracks || minutes) && (
              <div className="playlist-card-stats">
                {tracks && <span>{tracks}</span>}
                {tracks && minutes && <span className="playlist-card-dot" aria-hidden="true" />}
                {minutes && <span>{minutes}</span>}
              </div>
            )}
          </div>
          <button type="button" className="playlist-card-download"
            aria-label={`Download ${item.title}`} title="Download playlist"
            disabled={submitting}
            onClick={event => { event.stopPropagation(); onDownload(item); }}>
            <Download strokeWidth={2.25} aria-hidden="true" />
          </button>
        </div>
      </div>
    </article>
  );
});

const ExploreCard = memo(function ExploreCard({
  item, getArtwork, subscribeArtwork, loadArtwork, onOpen, onDownload, award, submitting,
}: {
  item: ExploreItem; getArtwork: GetExploreArtwork; subscribeArtwork: SubscribeExploreArtwork;
  loadArtwork: LoadExploreArtwork; onOpen: (item: ExploreItem) => void; onDownload: (item: ExploreItem) => void;
  award: boolean; submitting: boolean;
}) {
  if (item.kind === "playlist") {
    return (
      <PlaylistCard item={item} getArtwork={getArtwork} subscribeArtwork={subscribeArtwork}
        loadArtwork={loadArtwork} onOpen={onOpen} onDownload={onDownload} submitting={submitting} />
    );
  }
  const count = item.trackCount == null ? "" : `${item.trackCount} ${item.trackCount === 1 ? "track" : "tracks"}`;
  const byline = [item.byline, item.date?.slice(0, 4)].filter(Boolean).join(" · ");
  const showEdition = Boolean(item.edition && !item.title.toLowerCase().includes(item.edition.toLowerCase()));
  return (
    <article className="search-row panel preview-release">
      <CoverDownload item={item} getArtwork={getArtwork} subscribeArtwork={subscribeArtwork}
        loadArtwork={loadArtwork} disabled={submitting} onDownload={onDownload} />
      <Button className="search-result-main" aria-label={`Open ${item.title}`} onClick={() => onOpen(item)} data-feature-id={item.id}>
        <span className="search-copy">
          <strong title={item.title}>{item.title}</strong>
          {byline && <small title={byline}>{byline}</small>}
          {count && <small className="search-meta">{count}</small>}
          {(showEdition || (award && item.award)) && (
            <span className="explore-release-tags">
              {showEdition && <span className="preview-badge">{item.edition}</span>}
              {award && item.award && <span className="preview-badge">{item.award}</span>}
            </span>
          )}
        </span>
      </Button>
    </article>
  );
});

function ExploreSkeletonGrid({ category, label }: { category: ExploreCategory; label: string }) {
  const playlist = category === "playlists";
  return (
    <>
      <span className="sr-only" role="status">{label}</span>
      <div className={playlist ? "playlist-shelf" : "search-results cards preview-release-shelf"} aria-hidden="true">
        {Array.from({ length: playlist ? 6 : 12 }, (_, idx) => (
          playlist ? (
            <div key={idx} className="playlist-card explore-skeleton-card">
              <span className="explore-cover-art" data-loading="true" />
            </div>
          ) : (
            <div key={idx} className="search-row panel preview-release explore-skeleton-card">
              <span className="explore-cover search-art"><span className="explore-cover-art" data-loading="true" /></span>
              <span className="explore-skeleton-copy"><span /><span /></span>
            </div>
          )
        ))}
      </div>
    </>
  );
}

export const Explore = memo(function Explore({
  account, notify, scrollPane, portal, beforeQueue, onSetupAccount, initialCategory = "new_releases",
}: {
  account?: Account;
  notify: Notify;
  scrollPane: RefObject<HTMLElement | null>;
  portal?: RefObject<HTMLElement | null>;
  beforeQueue?: () => Promise<void>;
  onSetupAccount?: () => void;
  initialCategory?: ExploreCategory;
}) {
  const explore = useExplore({ account, scrollPane, notify, beforeQueue, initialCategory });
  const sentinelRef = useRef<HTMLDivElement>(null);
  const actionsRef = useRef({
    openItem: explore.openItem,
    submit: explore.submit,
    keepWarmViewport: explore.keepWarmViewport,
  });
  actionsRef.current = {
    openItem: explore.openItem,
    submit: explore.submit,
    keepWarmViewport: explore.keepWarmViewport,
  };
  const handleOpenItem = useCallback((item: ExploreItem) => actionsRef.current.openItem(item), []);
  const handleDownloadItem = useCallback((item: ExploreItem) => {
    void actionsRef.current.submit(item, "downloads", undefined, true);
  }, []);
  const hasMore = Boolean(explore.feed?.hasMore);

  useEffect(() => {
    if (!hasMore || explore.openingItem || explore.loading || explore.refreshing || explore.loadingMore || explore.loadMoreError) return;
    const node = sentinelRef.current;
    if (!node) return;
    const observer = new IntersectionObserver(entries => {
      if (!entries.some(entry => entry.isIntersecting)) return;
      void explore.loadMore();
    }, { root: scrollPane.current, rootMargin: "320px" });
    observer.observe(node);
    return () => observer.disconnect();
  }, [hasMore, explore.openingItem, explore.loading, explore.refreshing, explore.loadingMore, explore.loadMoreError, explore.loadMore, scrollPane]);

  // Measure the first viewport from existing cards only when shelf width or feed root changes.
  const firstItem = explore.feed?.items[0]?.id;
  useEffect(() => {
    const shelf = explore.shelf.current;
    if (!shelf || explore.openingItem || !firstItem) return;
    let lastWidth = -1;
    const update = (force = false) => {
      const width = shelf.clientWidth;
      if (!force && width === lastWidth) return;
      lastWidth = width;
      const cards = [...shelf.querySelectorAll<HTMLElement>("[data-feature-id]")].slice(0, 24);
      if (!cards.length) return;
      const top = cards[0].getBoundingClientRect().top;
      const height = Math.max(1, (scrollPane.current?.clientHeight ?? window.innerHeight) - 100);
      const ids = cards.filter(card => card.getBoundingClientRect().top - top < height).map(card => card.dataset.featureId!);
      actionsRef.current.keepWarmViewport(ids);
    };
    update(true);
    const observer = new ResizeObserver(() => update(false)); observer.observe(shelf);
    return () => observer.disconnect();
  }, [firstItem, explore.category, explore.selectedGenres, explore.openingItem, scrollPane]);

  if (!explore.accountReady) {
    return (
      <section className="panel empty">
        <h2>Sign in to explore Qobuz</h2>
        <p>Connect your account to browse featured releases and playlists.</p>
        <Button className="primary" onClick={onSetupAccount}>Set up account</Button>
      </section>
    );
  }

  if (explore.openingItem) {
    const item = explore.detail?.item ?? explore.openingItem;
    return (
      <ExploreTracks key={`${account?.epoch ?? 0}:${exploreKey(item.kind, item.id)}`} item={item} detail={explore.detail}
        loading={explore.detailLoading} error={explore.detailError} retry={explore.retryDetail}
        back={explore.back} titleRef={explore.titleRef}
        getArtwork={explore.getArtwork} subscribeArtwork={explore.subscribeArtwork}
        loadArtwork={explore.loadArtwork} genreLabels={explore.genreLabels}
        previewEligible={explore.previewEligible} previewOnly={account?.accessMode === "preview"}
        submitting={explore.submitting} selectedTracks={explore.selectedTracks} wholeItem={explore.wholeItem}
        onToggleWhole={() => { explore.setWholeItem(prev => !prev); explore.setSelectedTracks([]); }}
        onToggleTrack={(trackId, on) => explore.setSelectedTracks(prev => on ? (prev.includes(trackId) ? prev : [...prev, trackId]) : prev.filter(id => id !== trackId))}
        onToggleAllTracks={(trackIds, on) => explore.setSelectedTracks(on ? trackIds : [])}
        onSubmit={destination => void explore.submit(item, destination, explore.wholeItem ? undefined : explore.selectedTracks, explore.wholeItem)} />
    );
  }

  const items = explore.feed?.items ?? [];
  const activeLabel = exploreCategories.find(entry => entry.id === explore.category)?.label ?? "Items";
  const categoryLayoutKey = explore.visibleCategories.map(entry => entry.id).join(",");

  return (
    <section className="preview-explore" aria-label="Featured catalog" ref={explore.shelf}>
      <div className="toolbar preview-split explore-toolbar">
        {explore.visibleCategories.length > 0 && (
          <MovingChoices className="mode-picker preview-categories" value={explore.category}
            layoutKey={categoryLayoutKey} role="group" aria-label="Explore categories">
            {explore.visibleCategories.map(({ id, label }) => (
              <Button key={id} data-choice={id} aria-pressed={explore.category === id} onClick={() => explore.selectCategory(id)}>
                {label}
              </Button>
            ))}
          </MovingChoices>
        )}
        <div className="actions">
          <GenreFilter genres={explore.genres} labels={explore.genreLabels} selected={explore.selectedGenres}
            change={explore.changeGenres} open={explore.genresOpen} setOpen={explore.setGenresOpen}
            disabled={!explore.genres.length} portal={portal} />
          <Button className="ghost preview-icon" aria-label="Refresh featured music" aria-busy={explore.refreshing}
            disabled={explore.refreshing || explore.loading} onClick={explore.refresh}>
            <RotateCw className={explore.refreshing ? "icon spin" : "icon"} aria-hidden />
          </Button>
        </div>
      </div>
      {explore.error ? (
        <div className="empty panel" role="alert">
          <p>{explore.error}</p>
          <Button onClick={explore.refresh}>Retry</Button>
        </div>
      ) : explore.refreshing || !explore.feed ? (
        <ExploreSkeletonGrid category={explore.category}
          label={explore.refreshing ? "Refreshing featured music…" : "Loading featured music…"} />
      ) : items.length ? (
        <>
          <div key={explore.category} data-motion-surface
            className={explore.category === "playlists" ? "playlist-shelf" : "search-results cards preview-release-shelf"}>
            {items.map(item => (
              <ExploreCard key={`${account?.epoch ?? 0}:${exploreKey(item.kind, item.id)}`} item={item}
                getArtwork={explore.getArtwork} subscribeArtwork={explore.subscribeArtwork}
                loadArtwork={explore.loadArtwork}
                onOpen={handleOpenItem} award={explore.category === "awards"} submitting={explore.submitting}
                onDownload={handleDownloadItem} />
            ))}
          </div>
          {hasMore && !explore.loadMoreError && (
            <div ref={sentinelRef} className="explore-load-sentinel" aria-hidden="true" />
          )}
          {explore.loadingMore && <p className="explore-more-status" role="status">Loading more…</p>}
          {explore.loadMoreError && (
            <p className="notice error explore-more-error" role="alert">
              {explore.loadMoreError} <Button onClick={() => void explore.loadMore()}>Retry</Button>
            </p>
          )}
        </>
      ) : (
        <div className="empty panel">
          <p>{explore.selectedGenres.length ? `No ${activeLabel.toLowerCase()} match the selected genres.` : `No ${activeLabel.toLowerCase()} available right now.`}</p>
          {explore.selectedGenres.length > 0 && <Button onClick={() => explore.changeGenres([])}>Show all genres</Button>}
        </div>
      )}
    </section>
  );
});
