import { memo, useEffect, useMemo, useState, useSyncExternalStore, type RefObject } from "react";
import type { ExploreArtwork, Destination, ExploreDetail, ExploreItem, SearchRow } from "@/lib/desktop";
import { CatalogDetailHeader, CatalogTableHeading, ResultRow } from "./catalog-shared";
import { CoverArt } from "./explore-cover";
import { exploreArtworkKey, type LoadExploreArtwork, type SubscribeExploreArtwork } from "@/lib/use-explore-artwork";
import { Button } from "./ui/primitives";

const WHITESPACE = /\s+/;

function countWords(text: string): number {
  const trimmed = text.trim();
  return trimmed ? trimmed.split(WHITESPACE).length : 0;
}

function ExploreDescription({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false);
  const collapsible = useMemo(() => countWords(text) > 40, [text]);
  if (!collapsible) return <p>{text}</p>;
  return (
    <div className="explore-description">
      <p className={expanded ? undefined : "explore-description-clamped"}>{text}</p>
      <button type="button" className="explore-description-toggle" aria-expanded={expanded}
        onClick={() => setExpanded(prev => !prev)}>
        {expanded ? "Show less" : "Read more"}
      </button>
    </div>
  );
}

function toCatalogRow(item: ExploreItem): SearchRow {
  return {
    key: { kind: "album", id: item.id },
    title: item.title,
    credits: [],
    byline: item.byline,
    edition: item.edition,
    date: item.date,
    genreId: item.genreId,
    bitDepth: item.bitDepth,
    sampleRate: item.sampleRate,
    hires: item.hires,
    explicit: item.explicit,
    streamable: item.streamable,
    trackCount: item.trackCount,
    disc: null,
    number: null,
    duration: item.duration,
    release: null,
  };
}

export const ExploreTracks = memo(function ExploreTracks({
  item, detail, loading, error, retry, back, titleRef, getArtwork, subscribeArtwork, loadArtwork, genreLabels,
  previewEligible, previewOnly, submitting, selectedTracks, wholeItem,
  onToggleWhole, onToggleTrack, onToggleAllTracks, onSubmit,
}: {
  item: ExploreItem;
  detail?: ExploreDetail;
  loading: boolean;
  error: string;
  retry: () => void;
  back: () => void;
  titleRef: RefObject<HTMLHeadingElement | null>;
  getArtwork: (key: string) => ExploreArtwork | null | undefined;
  subscribeArtwork: SubscribeExploreArtwork;
  loadArtwork: LoadExploreArtwork;
  genreLabels: Map<number, string>;
  previewEligible: boolean;
  previewOnly: boolean;
  submitting: boolean;
  selectedTracks: string[];
  wholeItem: boolean;
  onToggleWhole: () => void;
  onToggleTrack: (trackId: string, on: boolean) => void;
  onToggleAllTracks: (trackIds: string[], on: boolean) => void;
  onSubmit: (destination: Destination) => void;
}) {
  const cardKey = exploreArtworkKey(item.kind, item.id, false);
  const hiresKey = exploreArtworkKey(item.kind, item.id, true);
  const cardArtworkUrl = useSyncExternalStore(
    listener => subscribeArtwork(cardKey, listener),
    () => getArtwork(cardKey),
    () => undefined,
  );
  const hiresArtworkUrl = useSyncExternalStore(
    listener => subscribeArtwork(hiresKey, listener),
    () => getArtwork(hiresKey),
    () => undefined,
  );
  useEffect(() => {
    if (hiresArtworkUrl === undefined) loadArtwork(item.kind, item.id, true);
  }, [hiresArtworkUrl, item.id, item.kind, loadArtwork]);

  const displayArtwork = hiresArtworkUrl ?? cardArtworkUrl;
  const label = item.kind === "playlist" ? "Playlist" : "Release";
  const tracks = detail?.tracks ?? [];
  const catalogRow = useMemo(() => toCatalogRow(item), [item]);
  const selectedSet = useMemo(() => new Set(selectedTracks), [selectedTracks]);
  const eligibleTrackIds = useMemo(
    () => tracks.filter(track => previewEligible || track.streamable !== false).map(track => track.key.id),
    [tracks, previewEligible],
  );
  const canSubmit = (wholeItem || selectedTracks.length > 0) && !submitting;
  const wholeDisabled = submitting || (item.kind === "album" && !previewEligible && item.streamable === false);
  const artwork = (
    <span className={item.kind === "playlist" ? "search-art explore-detail-playlist-art" : "search-art"}>
      <CoverArt item={item} artwork={displayArtwork} loadArtwork={loadArtwork} hires />
    </span>
  );

  return (
    <section className="panel preview-explore-detail" data-motion-surface aria-label={`${label} details`}>
      <CatalogDetailHeader
        row={catalogRow}
        generation={0}
        label={label}
        titleRef={titleRef}
        back={back}
        backDisabled={submitting}
        supportingText={item.description ? <ExploreDescription text={item.description} /> : null}
        artwork={artwork}
        actions={
          <Button aria-pressed={wholeItem} disabled={wholeDisabled} onClick={onToggleWhole}>
            Select {label.toLowerCase()}
          </Button>
        }
        trailingActions={
          <div className="explore-selection-actions">
            <Button disabled={!canSubmit} onClick={() => onSubmit("bookmarks")}>Add to Bookmarks</Button>
            <Button className="primary" disabled={!canSubmit} onClick={() => onSubmit("downloads")}>
              {previewOnly ? "Queue MP3 previews" : "Add to Downloads"}
            </Button>
          </div>
        }
      />
      <span className="sr-only" role="status">
        {wholeItem ? `${label} selected` : `${selectedTracks.length} selected`}
      </span>
      {error ? (
        <p className="notice error" role="alert">
          {error} <Button onClick={retry} disabled={loading || submitting}>Retry</Button>
        </p>
      ) : loading && !detail ? (
        <p className="search-status" role="status">Loading tracks…</p>
      ) : tracks.length ? (
        <>
          <CatalogTableHeading label="Track" selection={{
            checked: eligibleTrackIds.length > 0 && selectedTracks.length === eligibleTrackIds.length && !wholeItem,
            mixed: selectedTracks.length > 0 && selectedTracks.length < eligibleTrackIds.length && !wholeItem,
            disabled: wholeItem || !eligibleTrackIds.length || submitting,
            change: on => onToggleAllTracks(eligibleTrackIds, on),
          }} />
          <ul className="search-results table">
            {tracks.map((row, index) => (
              <ResultRow
                key={row.key.id}
                row={row.number == null ? { ...row, number: index + 1 } : row}
                numbered
                generation={0}
                genre={row.genreId == null ? undefined : genreLabels.get(row.genreId)}
                previewOnly={previewEligible}
                checked={wholeItem || selectedSet.has(row.key.id)}
                disabled={(!previewEligible && row.streamable === false) || wholeItem || submitting}
                toggle={on => onToggleTrack(row.key.id, on)}
              />
            ))}
          </ul>
        </>
      ) : (
        <p className="empty">No tracks available.</p>
      )}
    </section>
  );
});
