import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { Notify } from "@/components/toast";
import {
  desktop, errorCode, errorMessage, type Account, type Destination, type ExploreCategory,
  type ExploreDetail, type ExploreFeed, type ExploreItem, type ExploreItemKind, type SearchGenre,
} from "./desktop";
import { isPreviewEligible, loadSearchGenres } from "./use-catalog-search";

export const exploreCategories: readonly { id: ExploreCategory; label: string }[] = [
  { id: "new_releases", label: "New Releases" },
  { id: "playlists", label: "Playlists" },
  { id: "essentials", label: "Essentials" },
  { id: "top_albums", label: "Top Albums" },
  { id: "awards", label: "Awards" },
];

export const exploreKey = (kind: ExploreItemKind, id: string) => `${kind}:${id}`;

export function useExplore({
  account, scrollPane, notify, beforeQueue, initialCategory = "new_releases",
}: {
  account?: Account; scrollPane: RefObject<HTMLElement | null>; notify: Notify;
  beforeQueue?: () => Promise<void>; initialCategory?: ExploreCategory;
}) {
  const [category, setCategory] = useState<ExploreCategory>(initialCategory);
  const [genres, setGenres] = useState<SearchGenre[]>([]);
  const [selectedGenres, setSelectedGenres] = useState<number[]>([]);
  const [genresOpen, setGenresOpen] = useState(false);
  const [feed, setFeed] = useState<ExploreFeed>();
  const [loading, setLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [openingItem, setOpeningItem] = useState<ExploreItem>();
  const [detail, setDetail] = useState<ExploreDetail>();
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState("");
  const [selectedTracks, setSelectedTracks] = useState<string[]>([]);
  const [wholeItem, setWholeItem] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [artwork, setArtwork] = useState<Record<string, string | null>>({});

  const seq = useRef(0);
  const opener = useRef<string | undefined>(undefined);
  const shelf = useRef<HTMLElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const shelfScroll = useRef(0);
  const artworkRef = useRef<Record<string, string | null>>({});
  const artworkInFlight = useRef(new Set<string>());
  const accountReady = account === undefined || account.state === "ready";
  const accountEpoch = account?.epoch ?? 0;

  const nextSeq = () => (seq.current = Math.max(Date.now() * 1000, seq.current + 1));

  const resetDetail = useCallback((item?: ExploreItem) => {
    setOpeningItem(item); setDetail(undefined); setDetailError(""); setSelectedTracks([]); setWholeItem(false);
  }, []);

  const fetchFeed = useCallback(async (cat: ExploreCategory, genreIds: number[], isRefresh = false) => {
    const request = nextSeq();
    if (isRefresh) setRefreshing(true); else setLoading(true);
    setError("");
    try {
      const result = await desktop.exploreFeed({ sequence: request, category: cat, genres: genreIds, refresh: isRefresh });
      if (seq.current === request) setFeed(result);
    } catch (err) {
      if (seq.current === request && errorCode(err) !== "explore_cancelled") setError(errorMessage(err));
    } finally {
      if (seq.current === request) { setLoading(false); setRefreshing(false); }
    }
  }, []);

  const loadDetail = useCallback(async (item: ExploreItem) => {
    const request = nextSeq();
    setDetailLoading(true); setDetailError("");
    try {
      const result = await desktop.exploreDetail({ sequence: request, kind: item.kind, id: item.id });
      if (seq.current === request) { setDetail(result); setOpeningItem(result.item); }
    } catch (err) {
      if (seq.current === request && errorCode(err) !== "explore_cancelled") setDetailError(errorMessage(err));
    } finally {
      if (seq.current === request) setDetailLoading(false);
    }
  }, []);

  const loadArtwork = useCallback((kind: ExploreItemKind, id: string) => {
    const key = exploreKey(kind, id);
    if (key in artworkRef.current || artworkInFlight.current.has(key)) return;
    artworkInFlight.current.add(key);
    const epoch = accountEpoch;
    void desktop.exploreArtwork(kind, id).then(url => {
      if (epoch !== accountEpoch) return;
      artworkRef.current[key] = url;
      setArtwork(prev => (prev[key] === url ? prev : { ...prev, [key]: url }));
    }).catch(() => {
      if (epoch !== accountEpoch) return;
      artworkRef.current[key] = null;
      setArtwork(prev => (key in prev ? prev : { ...prev, [key]: null }));
    }).finally(() => artworkInFlight.current.delete(key));
  }, [accountEpoch]);

  useEffect(() => {
    artworkRef.current = {}; artworkInFlight.current.clear(); setArtwork({}); resetDetail();
    if (!accountReady) {
      nextSeq(); setFeed(undefined); setError(""); setGenresOpen(false);
      return;
    }
    let mounted = true;
    void loadSearchGenres().then(value => { if (mounted) setGenres(value); }).catch(() => undefined);
    void fetchFeed(category, selectedGenres);
    return () => { mounted = false; };
  }, [accountReady, accountEpoch]);

  useLayoutEffect(() => {
    if (openingItem) {
      scrollPane.current?.scrollTo({ top: 0, behavior: "instant" });
      titleRef.current?.focus({ preventScroll: true });
    } else if (opener.current) {
      scrollPane.current?.scrollTo({ top: shelfScroll.current, behavior: "instant" });
      shelf.current?.querySelector<HTMLElement>(`[data-feature-id="${CSS.escape(opener.current)}"]`)?.focus({ preventScroll: true });
      opener.current = undefined;
    }
  }, [openingItem, scrollPane]);

  const selectCategory = (next: ExploreCategory) => {
    setCategory(next); setGenresOpen(false); opener.current = undefined; resetDetail();
    scrollPane.current?.scrollTo({ top: 0, behavior: "instant" });
    void fetchFeed(next, selectedGenres);
  };

  const changeGenres = (ids: number[]) => { setSelectedGenres(ids); void fetchFeed(category, ids); };

  const openItem = (item: ExploreItem) => {
    shelfScroll.current = scrollPane.current?.scrollTop ?? 0; opener.current = item.id;
    setGenresOpen(false); resetDetail(item); void loadDetail(item);
  };

  const back = () => { nextSeq(); resetDetail(); };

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

  const genreLabels = useMemo(() => new Map(genres.map(genre => [genre.id, genre.label])), [genres]);
  return {
    accountReady, category, genres, genreLabels, selectedGenres, genresOpen, setGenresOpen,
    feed, loading, refreshing, error, openingItem, detail, detailLoading, detailError,
    selectedTracks, setSelectedTracks, wholeItem, setWholeItem, submitting, artwork,
    previewEligible: isPreviewEligible(account), shelf, titleRef,
    selectCategory, changeGenres, openItem, back, loadArtwork, submit,
    refresh: () => void fetchFeed(category, selectedGenres, true),
    retryDetail: () => { if (openingItem) void loadDetail(openingItem); },
  };
}
