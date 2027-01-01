import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { Notify } from "@/components/toast";
import {
  desktop, errorCode, errorMessage, type Account, type Destination, type ExploreCategory,
  type ExploreDetail, type ExploreFeed, type ExploreItem, type ExploreItemKind, type SearchGenre,
} from "./desktop";
import { isPreviewEligible, loadSearchGenres } from "./use-catalog-search";
import { useRequestActivity } from "./use-request-activity";
import { ExploreFeedCache, canonicalExploreGenres, exploreGenreKey } from "./explore-feed-cache";
import { useExploreArtwork } from "./use-explore-artwork";
export { exploreArtworkKey } from "./use-explore-artwork";

export const exploreCategories: readonly { id: ExploreCategory; label: string }[] = [
  { id: "new_releases", label: "New Releases" },
  { id: "playlists", label: "Playlists" },
  { id: "essentials", label: "Essentials" },
  { id: "top_albums", label: "Top Albums" },
  { id: "awards", label: "Awards" },
];

export const exploreKey = (kind: ExploreItemKind, id: string) => `${kind}:${id}`;

const noopSubscribe = () => () => {};
let lastExploreView: { epoch: number; category: ExploreCategory; genres: number[]; scrollTop: number } | undefined;

export function useExplore({
  account, scrollPane, notify, beforeQueue, initialCategory = "new_releases",
}: {
  account?: Account; scrollPane: RefObject<HTMLElement | null>; notify: Notify;
  beforeQueue?: () => Promise<void>; initialCategory?: ExploreCategory;
}) {
  const accountEpochInitial = account?.epoch ?? 0;
  const restored = lastExploreView && lastExploreView.epoch === accountEpochInitial ? lastExploreView : undefined;
  const [category, setCategory] = useState<ExploreCategory>(restored?.category ?? initialCategory);
  const [emptyCategories, setEmptyCategories] = useState<ExploreCategory[]>([]);
  const [genres, setGenres] = useState<SearchGenre[]>([]);
  const [selectedGenres, setSelectedGenres] = useState<number[]>(restored?.genres ?? []);
  const [genresOpen, setGenresOpen] = useState(false);
  const [feed, setFeed] = useState<ExploreFeed>();
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [loadMoreError, setLoadMoreError] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [openingItem, setOpeningItem] = useState<ExploreItem>();
  const [detail, setDetail] = useState<ExploreDetail>();
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState("");
  const [selectedTracks, setSelectedTracks] = useState<string[]>([]);
  const [wholeItem, setWholeItem] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const seq = useRef(0);
  const opener = useRef<string | undefined>(undefined);
  const shelf = useRef<HTMLElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const shelfScroll = useRef(0);
  const loadingMoreRef = useRef(false);
  const feedRef = useRef<ExploreFeed | undefined>(undefined);
  const emptySequence = useRef(0);
  const emptyRef = useRef<ExploreCategory[]>([]);
  const categoryRef = useRef<ExploreCategory>(category);
  const genresRef = useRef<number[]>(selectedGenres);
  const openingItemRef = useRef(false);
  const warmFeedsRef = useRef<ExploreFeedCache | null>(null);
  const warmFeeds = warmFeedsRef.current ??= new ExploreFeedCache();
  const warmEpoch = useRef(account?.epoch ?? 0);
  const feedEpoch = useRef<number | undefined>(undefined);
  const accountReady = account === undefined || account.state === "ready";
  const accountEpoch = account?.epoch ?? 0;
  if (warmEpoch.current !== accountEpoch || !accountReady) {
    warmFeeds.clear(); warmEpoch.current = accountEpoch;
  }

  feedRef.current = feed;
  emptyRef.current = emptyCategories;
  categoryRef.current = category;
  genresRef.current = selectedGenres;
  openingItemRef.current = Boolean(openingItem);

  const nextSeq = () => (seq.current = Math.max(Date.now() * 1000, seq.current + 1));
  const activity = useRequestActivity(accountEpoch, () => {
    nextSeq(); artworkState.park(); loadingMoreRef.current = false;
    setLoading(false); setRefreshing(false); setLoadingMore(false); setDetailLoading(false);
  }, accountReady);
  const artworkState = useExploreArtwork(accountEpoch, accountReady, activity);
  const { getArtwork, loadArtwork } = artworkState;
  const subscribeArtwork = artworkState.subscribeArtwork ?? noopSubscribe;
  const pendingScrollRestore = useRef<number | undefined>(restored?.scrollTop);

  useEffect(() => () => {
    const scrollTop = openingItemRef.current ? shelfScroll.current : (scrollPane.current?.scrollTop ?? 0);
    lastExploreView = { epoch: warmEpoch.current, category: categoryRef.current, genres: genresRef.current, scrollTop };
    warmFeeds.retainCategory?.(categoryRef.current);
    artworkState.retainCategory?.(categoryRef.current);
  }, [scrollPane]);

  const resetDetail = useCallback((item?: ExploreItem) => {
    artworkState.releaseDetail();
    setOpeningItem(item); setDetail(undefined); setDetailError(""); setSelectedTracks([]); setWholeItem(false);
  }, []);

  const fetchFeed = useCallback(async (cat: ExploreCategory, genreIds: number[], isRefresh = false) => {
    const accept = activity.capture();
    if (!accept()) return;
    const request = nextSeq();
    loadingMoreRef.current = false;
    setLoadingMore(false);
    setLoadMoreError("");
    const warm = warmFeeds.get(accountEpoch, cat, genreIds);
    setFeed(warm?.feed);
    if (isRefresh) setRefreshing(true); else setLoading(!warm);
    const staleWarm = Boolean(warm && Date.now() - warm.at >= 600_000);
    setError("");
    try {
      const result = await desktop.exploreFeed({
        sequence: request, category: cat, genres: genreIds, offset: 0, refresh: isRefresh || staleWarm,
      });
      if (!accept() || seq.current !== request) return;
      warmFeeds.put(accountEpoch, result, warm && !staleWarm && !isRefresh ? warm.at : Date.now());
      artworkState.keepWarm(cat, result.items.slice(0, cat === "playlists" ? 6 : 12));
      if (result.items.length === 0) {
        const nextEmpty = emptyRef.current.includes(cat) ? emptyRef.current : [...emptyRef.current, cat];
        emptyRef.current = nextEmpty;
        setEmptyCategories(nextEmpty);
        const fallback = exploreCategories.find(entry => !nextEmpty.includes(entry.id));
        if (fallback && fallback.id !== cat) {
          categoryRef.current = fallback.id;
          setCategory(fallback.id);
          setFeed(undefined);
          void fetchFeed(fallback.id, genreIds, false);
          return;
        }
        setFeed(result);
      } else {
        if (emptyRef.current.includes(cat)) {
          const nextEmpty = emptyRef.current.filter(id => id !== cat);
          emptyRef.current = nextEmpty;
          setEmptyCategories(nextEmpty);
        }
        setFeed(result);
      }
    } catch (err) {
      if (accept() && seq.current === request && errorCode(err) !== "explore_cancelled") setError(errorMessage(err));
    } finally {
      if (accept() && seq.current === request) { setLoading(false); setRefreshing(false); }
    }
  }, [accountEpoch]);

  const syncEmptyCategories = useCallback(async (genreIds: number[]) => {
    const accept = activity.capture();
    if (!accept()) return;
    const filter = exploreGenreKey(genreIds);
    const request = emptySequence.current;
    try {
      const known = await desktop.exploreEmptyCategories(genreIds);
      if (!accept() || filter !== exploreGenreKey(genresRef.current) || request !== emptySequence.current || !Array.isArray(known)) return;
      const merged = Array.from(new Set([...emptyRef.current, ...known]));
      if (merged.length !== emptyRef.current.length || merged.some((id, i) => emptyRef.current[i] !== id)) {
        emptyRef.current = merged;
        setEmptyCategories(merged);
      }
      if (merged.includes(categoryRef.current)) {
        const fallback = exploreCategories.find(entry => !merged.includes(entry.id));
        if (fallback) {
          categoryRef.current = fallback.id;
          setCategory(fallback.id);
          setFeed(undefined);
          void fetchFeed(fallback.id, genreIds, false);
        }
      }
    } catch {
      // Non-critical availability sync; individual feed fetches still hide empty tabs.
    }
  }, [fetchFeed]);

  const loadMore = useCallback(async () => {
    const accept = activity.capture();
    if (!accept()) return;
    const current = feedRef.current;
    if (!current || current.category !== category || !current.hasMore || loadingMoreRef.current || loading || refreshing) return;
    const request = nextSeq();
    loadingMoreRef.current = true;
    setLoadingMore(true);
    setLoadMoreError("");
    try {
      const page = await desktop.exploreFeed({
        sequence: request, category, genres: selectedGenres, offset: current.nextOffset, refresh: false,
      });
      if (!accept() || seq.current !== request) return;
      setFeed(prev => {
        if (!prev || prev.category !== page.category) return page;
        const seen = new Set(prev.items.map(item => exploreKey(item.kind, item.id)));
        const merged = [...prev.items];
        for (const item of page.items) {
          const key = exploreKey(item.kind, item.id);
          if (!seen.has(key)) { seen.add(key); merged.push(item); }
        }
        return {
          ...prev,
          items: merged,
          total: page.total ?? prev.total,
          nextOffset: page.nextOffset,
          hasMore: page.hasMore,
        };
      });
    } catch (err) {
      if (accept() && seq.current === request && errorCode(err) !== "explore_cancelled") setLoadMoreError(errorMessage(err));
    } finally {
      if (accept() && seq.current === request) {
        loadingMoreRef.current = false;
        setLoadingMore(false);
      }
    }
  }, [category, selectedGenres, loading, refreshing]);

  const loadDetail = useCallback(async (item: ExploreItem) => {
    const accept = activity.capture();
    if (!accept()) return;
    const request = nextSeq();
    setDetailLoading(true); setDetailError("");
    try {
      const result = await desktop.exploreDetail({ sequence: request, kind: item.kind, id: item.id });
      if (accept() && seq.current === request) { setDetail(result); setOpeningItem(result.item); }
    } catch (err) {
      if (accept() && seq.current === request && errorCode(err) !== "explore_cancelled") setDetailError(errorMessage(err));
    } finally {
      if (accept() && seq.current === request) setDetailLoading(false);
    }
  }, []);

  useEffect(() => {
    nextSeq(); resetDetail(); setFeed(undefined);
    emptySequence.current += 1;
    emptyRef.current = []; setEmptyCategories([]);
    if (!accountReady) {
      nextSeq(); setFeed(undefined); setError(""); setLoadMoreError(""); setLoadingMore(false); setGenresOpen(false);
      return;
    }
  }, [accountReady, accountEpoch]);

  useEffect(() => {
    if (!accountReady || !activity.state.current.active) return;
    const accept = activity.capture();
    const accountChanged = feedEpoch.current !== accountEpoch;
    feedEpoch.current = accountEpoch;
    void loadSearchGenres().then(value => { if (accept()) setGenres(value); }).catch(() => undefined);
    void syncEmptyCategories(genresRef.current);
    if (!accountChanged && openingItem) { if (!detail) void loadDetail(openingItem); }
    else if (accountChanged || !feedRef.current) void fetchFeed(categoryRef.current, genresRef.current);
    let stopListen: (() => void) | undefined;
    void listen("explore-updated", () => {
      if (accept()) void syncEmptyCategories(genresRef.current);
    }).then(unlisten => {
      if (accept()) stopListen = unlisten; else unlisten();
    }).catch(() => undefined);
    return () => { stopListen?.(); };
  }, [accountReady, accountEpoch, activity.activation]);

  useLayoutEffect(() => {
    if (openingItem) {
      scrollPane.current?.scrollTo({ top: 0, behavior: "instant" });
      titleRef.current?.focus({ preventScroll: true });
    } else if (opener.current) {
      scrollPane.current?.scrollTo({ top: shelfScroll.current, behavior: "instant" });
      shelf.current?.querySelector<HTMLElement>(`[data-feature-id="${CSS.escape(opener.current)}"]`)?.focus({ preventScroll: true });
      opener.current = undefined;
    } else if (pendingScrollRestore.current !== undefined && feed?.items.length) {
      const target = pendingScrollRestore.current;
      pendingScrollRestore.current = undefined;
      if (target > 0) scrollPane.current?.scrollTo({ top: target, behavior: "instant" });
    }
  }, [openingItem, feed?.items.length, scrollPane]);

  const selectCategory = (next: ExploreCategory) => {
    categoryRef.current = next;
    setCategory(next); setGenresOpen(false); opener.current = undefined; resetDetail();
    setFeed(warmFeeds.get(accountEpoch, next, selectedGenres)?.feed); setLoadMoreError(""); setLoadingMore(false);
    scrollPane.current?.scrollTo({ top: 0, behavior: "instant" });
    void fetchFeed(next, selectedGenres);
  };

  const changeGenres = (ids: number[]) => {
    ids = canonicalExploreGenres(ids); genresRef.current = ids;
    setSelectedGenres(ids); setFeed(warmFeeds.get(accountEpoch, category, ids)?.feed); setLoadMoreError(""); setLoadingMore(false);
    emptySequence.current += 1;
    emptyRef.current = []; setEmptyCategories([]);
    void syncEmptyCategories(ids);
    void fetchFeed(category, ids);
  };

  const openItem = (item: ExploreItem) => {
    shelfScroll.current = scrollPane.current?.scrollTop ?? 0; opener.current = item.id;
    setGenresOpen(false); resetDetail(item); void loadDetail(item);
  };

  const back = () => {
    const sequence = nextSeq(); resetDetail();
    void desktop.exploreCloseDetail(sequence, accountEpoch).catch(() => undefined);
  };

  const submit = async (item: ExploreItem, destination: Destination, trackIds?: string[], whole?: boolean) => {
    if (submitting) return;
    setSubmitting(true);
    try {
      if (destination === "downloads" && beforeQueue) await beforeQueue();
      const report = await desktop.exploreSubmit({
        kind: item.kind, id: item.id, trackIds, wholeItem: whole ?? (!trackIds || trackIds.length === 0), destination,
      });
      if (destination === "downloads") {
        if (!report.accepted && report.duplicates) notify(`Already in Downloads (${report.duplicates}).`, "info");
        else if (trackIds?.length) notify(`${report.accepted} selected ${report.accepted === 1 ? "track" : "tracks"} added to Downloads.`, "success");
        else notify(`${item.title} added to Downloads.`, "success");
      } else {
        notify(report.accepted ? "Saved to Bookmarks." : "Already saved in Bookmarks.", report.accepted ? "success" : "info");
      }
      if (openingItem) { setSelectedTracks([]); setWholeItem(false); }
    } catch (err) {
      notify(errorMessage(err), "error");
    } finally {
      setSubmitting(false);
    }
  };

  const visibleCategories = useMemo(
    () => exploreCategories.filter(entry => !emptyCategories.includes(entry.id)),
    [emptyCategories],
  );
  const visibleFeed = feed?.category === category ? feed : undefined;
  const genreLabels = useMemo(() => new Map(genres.map(genre => [genre.id, genre.label])), [genres]);
  return {
    accountReady, category, visibleCategories, genres, genreLabels, selectedGenres, genresOpen, setGenresOpen,
    feed: visibleFeed, loading, loadingMore, loadMoreError, refreshing, error, openingItem, detail, detailLoading, detailError,
    selectedTracks, setSelectedTracks, wholeItem, setWholeItem, submitting, getArtwork, subscribeArtwork,
    previewEligible: isPreviewEligible(account), shelf, titleRef,
    selectCategory, changeGenres, openItem, back, loadArtwork, loadMore, submit,
    refresh: () => {
      emptySequence.current += 1;
      emptyRef.current = []; setEmptyCategories([]);
      void fetchFeed(category, selectedGenres, true);
    },
    keepWarmViewport: (ids: string[]) => {
      const current = feedRef.current;
      if (!current) return;
      const idSet = new Set(ids);
      const items = current.items.slice(0, 24).filter(item => idSet.has(item.id));
      artworkState.keepWarm(category, items);
      if (!selectedGenres.length) void desktop.explorePinArtwork(category, items.map(item => item.id)).catch(() => undefined);
    },
    retryDetail: () => { if (openingItem) void loadDetail(openingItem); },
  };
}
