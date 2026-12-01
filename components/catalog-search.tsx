import { Grid2X2, List, Search, X } from "lucide-react";
import { memo, useEffect, useMemo, useRef, useState } from "react";
import { type Account, type Destination, type SearchSort, type SearchSubmissionReport } from "@/lib/desktop";
import { dialogExitMs, prepareDialogExit } from "@/lib/motion";
import { searchKey, useCatalogSearch } from "@/lib/use-catalog-search";
import { CatalogDetailHeader, CatalogSelectionFooter, CatalogTableHeading, LoadingRows, ResultRow } from "./catalog-shared";
import { Modal } from "./dialogs";
import { RecentBadges } from "./recent-searches";
import { Suggestions } from "./search-suggestions";
import { AnimatedSelect } from "./ui/animated-select";
import { GenreFilter } from "./ui/genre-filter";
import { MovingChoices } from "./ui/moving-choices";
import { Button } from "./ui/primitives";

const tabs = [{ kind: "album", label: "Releases" }, { kind: "track", label: "Tracks" }, { kind: "artist", label: "Artists" }] as const;
const sortOptions = [
  { value: "relevance", label: "Relevance" }, { value: "name_asc", label: "Name A–Z" },
  { value: "name_desc", label: "Name Z–A" }, { value: "date", label: "Release date" },
] as const satisfies readonly { value: SearchSort; label: string }[];

export const CatalogSearch = memo(function CatalogSearch({
  open, close, account, beforeQueue, onSubmit, initialQuery,
}: {
  open: boolean; close: () => void; account?: Account; beforeQueue: () => Promise<void>;
  onSubmit: (report: SearchSubmissionReport, destination: Destination) => void; initialQuery?: string;
}) {
  const search = useCatalogSearch(open, account, beforeQueue, onSubmit);
  const [leaving, setLeaving] = useState(false);
  const [filterOpen, setFilterOpen] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const genreTrigger = useRef<HTMLButtonElement>(null);
  const anchor = useRef<{ key: string; top: number }>(undefined);
  const mounted = useRef(true);
  const ranInitial = useRef(false);

  const group = search.group;
  const detail = search.frame?.value;
  const numbered = search.frame?.key.kind === "album";
  const layout = numbered ? "table" : search.layout;
  const generation = search.snapshot?.generation ?? 0;
  const hasHints = search.hints.length > 0;
  const labels = useMemo(() => new Map(search.genres.map(genre => [genre.id, genre.label])), [search.genres]);
  const canSubmit = !search.pending && !search.writing && search.chosen.length > 0;
  const genreDisabled = !search.draft.trim() || !search.genres.length || search.writing;

  useEffect(() => {
    if (open && initialQuery && !ranInitial.current) {
      ranInitial.current = true;
      search.queryChange(initialQuery, true);
    }
  }, [open, initialQuery]);

  useEffect(() => {
    if (!open || genreDisabled) setFilterOpen(false);
  }, [open, genreDisabled]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    const saved = anchor.current;
    if (!saved || !scroll.current || search.pending) return;
    const row = Array.from(scroll.current.querySelectorAll<HTMLElement>("[data-search-key]")).find(row => row.dataset.searchKey === saved.key);
    if (row) scroll.current.scrollTop += row.getBoundingClientRect().top - saved.top;
    anchor.current = undefined;
  }, [group, search.pending]);

  useEffect(() => {
    if (scroll.current) scroll.current.scrollTop = 0;
  }, [search.kind, search.frame?.key.id, generation, layout]);

  function loadMore() {
    const box = scroll.current;
    const top = box?.getBoundingClientRect().top;
    const row = top === undefined ? undefined : Array.from(box!.querySelectorAll<HTMLElement>("[data-search-key]"))
      .find(row => row.getBoundingClientRect().bottom > top);
    if (row?.dataset.searchKey) anchor.current = { key: row.dataset.searchKey, top: row.getBoundingClientRect().top };
    search.more();
  }

  async function dismiss(closeFilterFirst = false) {
    if (leaving || search.writing) return;
    if (closeFilterFirst && hasHints) {
      search.hideSuggestions();
      return;
    }
    search.hideSuggestions();
    if (closeFilterFirst && filterOpen) {
      setFilterOpen(false);
      genreTrigger.current?.focus();
      return;
    }
    search.interrupt();
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      close();
      return;
    }
    prepareDialogExit(dialog.current);
    setLeaving(true);
    await new Promise(resolve => window.setTimeout(resolve, dialogExitMs));
    if (!mounted.current) return;
    close();
    setLeaving(false);
  }

  if (!open) return null;
  return (
    <Modal title="Search Qobuz" className="catalog-search" motion={leaving ? "exit" : "enter"} dialogRef={dialog}
      cancel={() => void dismiss(true)} busy={search.writing || leaving} heading={id => (
        <header className="search-head">
          <div className="search-headline">
            <div>
              <h2 id={id}>Search Qobuz</h2>
              {!!search.snapshot?.history && (
                <div className="search-history">
                  <span>Artist activity · {search.snapshot.history} {search.snapshot.history === 1 ? "release" : "releases"}</span>
                  <Button className="ghost" onClick={() => search.setResetting(true)} disabled={search.writing}>Clear search ranking history</Button>
                </div>
              )}
              {search.snapshot?.historyError && <span className="search-status" role="status">Artist activity is temporarily unavailable.</span>}
            </div>
            <Button className="search-close" aria-label="Close search" onClick={() => void dismiss()} disabled={search.writing}><X /></Button>
          </div>
          <form className="search-query" onSubmit={event => { event.preventDefault(); search.submitSearch(); }}>
            <Search className="icon" aria-hidden />
            <input ref={input} data-initial-focus type="search" role="combobox"
              aria-label="Search Qobuz catalog" aria-autocomplete="list" aria-expanded={hasHints}
              aria-controls={hasHints ? "preview-search-suggestions" : undefined}
              aria-activedescendant={search.activeHint >= 0 ? `preview-suggestion-${search.activeHint}` : undefined}
              placeholder="Search tracks, releases or artists" autoComplete="off" spellCheck={false} maxLength={512}
              value={search.draft} disabled={search.writing || leaving}
              onChange={event => search.inputChange(event.target.value)}
              onKeyDown={event => {
                if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                if (search.suggestionKeyDown(event) || event.key !== "Escape") return;
                event.preventDefault();
                event.stopPropagation();
                void dismiss(true);
              }} />
            <Button className="ghost" disabled={!search.draft || search.writing} onClick={() => {
              setFilterOpen(false);
              search.hideSuggestions();
              search.queryChange("");
              input.current?.focus();
            }}>Clear</Button>
            {hasHints && (
              <Suggestions hints={search.hints} active={search.activeHint} select={value => {
                search.selectSuggestion(value);
                input.current?.focus();
              }} />
            )}
          </form>
        </header>
      )}>
      <div className="search-toolbar">
        <div className="search-tabs" role="tablist" aria-label="Search categories">
          {tabs.map(({ kind, label }, index) => (
            <Button key={kind} role="tab" id={`search-tab-${kind}`} aria-controls="catalog-results"
              aria-selected={search.kind === kind} tabIndex={search.kind === kind ? 0 : -1} disabled={search.writing}
              onKeyDown={event => {
                const move = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
                if (!move) return;
                event.preventDefault();
                const next = tabs[(index + tabs.length + move) % tabs.length].kind;
                search.tabChange(next);
                document.getElementById(`search-tab-${next}`)?.focus();
              }}
              onClick={() => search.tabChange(kind)}>
              {label}{search.snapshot && <span className="search-tab-count">{search.snapshot.groups[kind].count}</span>}
            </Button>
          ))}
        </div>
        <div className="search-controls">
          <GenreFilter genres={search.genres} labels={labels} selected={search.filter} change={search.filterChange}
            open={filterOpen} setOpen={setFilterOpen} disabled={genreDisabled} portal={dialog}
            boundary={dialog.current} triggerRef={genreTrigger} />
          <AnimatedSelect compact wide portal={dialog} label="Sort results (artist activity first)" items={sortOptions}
            value={search.sort} change={search.sortChange} disabled={search.writing} />
          <MovingChoices className="mode-picker search-view" role="group" aria-label="Result layout" value={search.layout}>
            <Button data-choice="cards" aria-label="Cards" title="Cards" aria-pressed={search.layout === "cards"} onClick={() => search.setLayout("cards")}><Grid2X2 className="icon" /></Button>
            <Button data-choice="table" aria-label="Table" title="Table" aria-pressed={search.layout === "table"} onClick={() => search.setLayout("table")}><List className="icon" /></Button>
          </MovingChoices>
        </div>
      </div>
      <div id="catalog-results" className="search-body" role="tabpanel" aria-labelledby={`search-tab-${search.kind}`} ref={scroll}>
        {search.frame && (
          <CatalogDetailHeader row={detail?.row} generation={generation} label={numbered ? "Release" : "Artist"}
            back={search.back} backDisabled={search.writing}
            supportingText={!numbered && detail ? `${detail.group.count} matching ${detail.group.count === 1 ? "release" : "releases"} results found` : undefined}
            actions={<>
              {numbered && (
                <Button aria-pressed={search.frame.whole} disabled={(!search.previewEligible && detail?.row.streamable !== true) || search.writing} onClick={search.toggleWhole}>
                  Select release
                </Button>
              )}
              {!numbered && search.eligible.length > 0 && (
                <Button disabled={search.writing} onClick={() => search.toggle(search.eligible.map(row => row.key), search.chosen.length !== search.eligible.length)}>
                  {search.chosen.length === search.eligible.length ? "Deselect loaded releases" : `Select ${search.eligible.length} loaded releases`}
                </Button>
              )}
            </>} />
        )}
        {search.failure && <p className="notice error" role="alert">{search.failure} <Button onClick={search.retry} disabled={search.pending || search.writing}>Retry</Button></p>}
        {!search.failure && account?.state !== "ready" && (
          <div className="search-empty">
            <h3>{account?.state === "validating" ? "Validating Qobuz account…" : "Qobuz account required"}</h3>
            <p>Validate your account in Settings → Account.</p>
          </div>
        )}
        {group?.error && (
          <div className="notice error" role="alert">
            {group.count > 0 && "Partial results. "}{group.error.message}
            {group.error.retryable && <Button onClick={search.retry} disabled={search.pending || search.writing}>Retry</Button>}
          </div>
        )}
        {group?.rows.length ? (
          <>
            {layout === "table" && (
              <CatalogTableHeading
                label={numbered ? "Track" : detail?.row.key.kind === "artist" ? "Releases" : tabs.find(tab => tab.kind === search.kind)?.label}
                selection={group.rows[0].key.kind === "track" ? {
                  checked: search.eligible.length > 0 && search.chosen.length === search.eligible.length && !search.frame?.whole,
                  mixed: search.chosen.length > 0 && search.chosen.length < search.eligible.length && !search.frame?.whole,
                  disabled: Boolean(search.frame?.whole) || !search.eligible.length || search.writing,
                  change: on => search.toggle(search.eligible.map(row => row.key), on),
                } : undefined}
              />
            )}
            <ul data-motion-surface key={`${search.kind}:${layout}`} className={`search-results ${layout}`}>
              {group.rows.map(row => (
                <ResultRow key={searchKey(row.key)} row={row} generation={generation} numbered={numbered}
                  genre={row.genreId === null ? undefined : labels.get(row.genreId)} previewOnly={search.previewEligible}
                  disabled={(!search.previewEligible && row.streamable !== true) || search.writing || Boolean(search.frame?.whole)}
                  checked={search.checked.has(searchKey(row.key))} toggle={on => search.toggle([row.key], on)}
                  open={key => { if (!search.writing) void search.fetchDetail(key); }} />
              ))}
            </ul>
            {search.pending && <p className="search-status" role="status">Loading more results…</p>}
          </>
        ) : search.pending ? <LoadingRows layout={layout} /> : !search.failure && !group?.error && account?.state === "ready" && (
          !search.draft.trim() ? (
            <RecentBadges entries={search.recent} remove={search.removeRecent} clear={search.clearRecent}
              focusSearch={() => input.current?.focus({ preventScroll: true })}
              select={value => { search.selectRecent(value); input.current?.focus(); }} />
          ) : (
            <div className="search-empty">
              <h3>{group?.cursor || group?.limited ? "No matches in loaded results" : "No matches"}</h3>
              <p>Check the spelling, use at least three characters per prefix, or adjust the genre filters.</p>
            </div>
          )
        )}
        {group?.cursor && <Button className="search-more" disabled={search.pending || search.writing} onClick={loadMore}>Load more</Button>}
        {group?.limited && <p className="search-status">The loaded result limit was reached. Narrow the search to see other matches.</p>}
      </div>
      <CatalogSelectionFooter
        status={search.chosen.length ? `${search.chosen.length} selected` : group && search.draft.trim() ? `${group.count} results found` : "Select items to continue"}
        canSubmit={canSubmit}
        add={destination => void search.submit(destination)}
        downloadLabel={account?.accessMode === "preview" ? "Queue MP3 previews" : undefined}
      />
      {(search.review || search.resetting) && (
        <div className="search-confirm panel" role="alert">
          {search.review ? (
            <>
              <strong>Add {search.review.result.count} selected releases?</strong>
              <p>Only the selected releases loaded for this artist will be added.</p>
              <div className="actions">
                <Button onClick={search.interrupt}>Cancel</Button>
                <Button className="primary" disabled={search.writing} onClick={() => {
                  if (search.review?.result.token) void search.submit(search.review.destination, search.review.result.token);
                }}>Add {search.review.result.count} releases</Button>
              </div>
            </>
          ) : (
            <>
              <strong>Clear search ranking history?</strong>
              <p>New activity will build your ranking history again.</p>
              <div className="actions">
                <Button onClick={() => search.setResetting(false)}>Cancel</Button>
                <Button className="danger" disabled={search.writing} onClick={() => void search.clearHistory()}>Clear history</Button>
              </div>
            </>
          )}
        </div>
      )}
    </Modal>
  );
});
