import { ArrowLeft, ArrowRight, Bookmark, Disc3, Download, Music } from "lucide-react";
import { memo, useEffect, useRef, useState, type ChangeEvent, type ReactNode, type RefObject } from "react";
import { desktop, type Destination, type SearchId, type SearchRow } from "@/lib/desktop";
import { nearArtworkObserver } from "@/lib/explore-observers";
import { Button } from "./ui/primitives";

const rowKey = ({ kind, id }: SearchId) => `${kind}:${id}`;
const WHITESPACE = /\s+/;

export const Artwork = memo(function Artwork({ row, generation }: { row: SearchRow; generation: number }) {
  const ref = useRef<HTMLSpanElement>(null);
  const [image, setImage] = useState<string | null | undefined>(undefined);
  const [near, setNear] = useState(false);
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    let current = true;
    let fetched = false;
    setImage(undefined);
    setNear(false);
    const stop = nearArtworkObserver.observe(node, isNear => {
      if (!current) return;
      setNear(isNear);
      if (!isNear || fetched) return;
      fetched = true;
      void desktop.searchArtwork(generation, row.key).then(url => {
        if (current) setImage(url);
      }).catch(() => {
        if (current) setImage(null);
      });
    });
    return () => { current = false; stop(); };
  }, [generation, row.key.kind, row.key.id]);
  const loading = near && image === undefined;
  return (
    <span className="search-art" data-loading={loading || undefined} ref={ref} aria-hidden>
      {image ? <img src={image} alt="" loading="lazy" decoding="async" /> : loading ? null : row.key.kind === "artist"
        ? <span className="search-initials">{row.title.split(WHITESPACE).slice(0, 2).map(word => Array.from(word)[0]).join("")}</span>
        : <Disc3 />}
    </span>
  );
});

export const Quality = memo(function Quality({ row }: { row: SearchRow }) {
  const specs = [row.bitDepth ? `${row.bitDepth}-bit` : null, row.sampleRate ? `${row.sampleRate} kHz` : null].filter(Boolean).join(" / ");
  if (!specs && !row.hires && !row.explicit) return null;
  return (
    <span className="search-quality">
      {specs && <span>{specs}</span>}
      {(row.hires || row.explicit) && (
        <span className="search-badges">
          {row.hires && <span className="search-hires"><Music /> Hi-Res</span>}
          {row.explicit && <span>Explicit</span>}
        </span>
      )}
    </span>
  );
});

function Checkbox({ label, checked, mixed, disabled, change }: {
  label: string; checked: boolean; mixed?: boolean; disabled?: boolean; change: (event: ChangeEvent<HTMLInputElement>) => void;
}) {
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => { if (ref.current) ref.current.indeterminate = Boolean(mixed); }, [mixed]);
  return <input ref={ref} type="checkbox" aria-label={label} checked={checked} disabled={disabled} onChange={change} />;
}

export const ResultRow = memo(function ResultRow({
  row, generation, checked, disabled, numbered, genre, previewOnly, toggle, open,
}: {
  row: SearchRow; generation: number; checked: boolean; disabled: boolean; numbered: boolean; genre?: string;
  previewOnly?: boolean;
  toggle: (on: boolean) => void; open?: (key: SearchId) => void;
}) {
  const artist = row.key.kind === "artist";
  const track = row.key.kind === "track";
  const release = row.release;
  const title = row.title;
  const edition = row.edition && !row.title.includes(row.edition) ? row.edition : null;
  const byline = row.credits.map(credit => credit.name).join(", ") || row.byline;
  const duration = row.duration == null ? "" : `${Math.floor(row.duration / 60)}:${String(row.duration % 60).padStart(2, "0")}`;
  const meta = [edition, row.date?.slice(0, 4), genre, row.trackCount == null ? "" : `${row.trackCount} tracks`, track ? duration : ""].filter(Boolean).join(" · ");
  return (
    <li className="search-row" data-search-key={rowKey(row.key)} data-track={track || undefined} data-checked={checked || undefined}>
      {numbered && <span className="search-track-number">{row.number ?? "–"}</span>}
      <button type="button" className="search-result-main" aria-pressed={track ? checked : undefined}
        disabled={track && disabled} onClick={() => track ? toggle(!checked) : open?.(row.key)}>
        {!numbered && <Artwork key={generation} row={row} generation={generation} />}
        <span className="search-copy">
          <strong title={title}>{title}</strong>
          {byline && <small title={byline}>{byline}</small>}
          {meta && <small title={meta} className="search-meta">{meta}</small>}
          {!previewOnly && !artist && row.streamable === false && <small className="search-meta">Unavailable for this account</small>}
          <Quality row={row} />
        </span>
      </button>
      {track && !numbered && release && (
        <Button className="search-open-release" title="Open release"
          aria-label={`Open release for ${title}`} onClick={() => open?.({ kind: "album", id: release })}>
          <ArrowRight className="icon" />
        </Button>
      )}
      {!artist && (
        <label className="search-check">
          <Checkbox label={`Select ${title}`} checked={checked} disabled={disabled} change={event => toggle(event.target.checked)} />
        </label>
      )}
    </li>
  );
});

export function CatalogDetailHeader({
  row, generation, label, back, backDisabled, actions, trailingActions, artwork, supportingText, titleRef,
}: {
  row?: SearchRow; generation: number; label: string; back: () => void; backDisabled?: boolean;
  actions?: ReactNode; trailingActions?: ReactNode; artwork?: ReactNode;
  supportingText?: ReactNode; titleRef?: RefObject<HTMLHeadingElement | null>;
}) {
  return (
    <div className="search-detail" data-motion-surface>
      <div className="search-detail-actions">
        <Button className="with-icon" onClick={back} disabled={backDisabled}><ArrowLeft className="icon" /> Back</Button>
        {actions}
        {trailingActions}
      </div>
      {row && (
        <div className="search-detail-summary">
          {artwork ?? <Artwork key={rowKey(row.key)} row={row} generation={generation} />}
          <div>
            <span className="search-meta">{label}</span>
            <h3 ref={titleRef} tabIndex={titleRef ? -1 : undefined}>{row.title}</h3>
            {row.byline && <p>{row.byline}</p>}
            {typeof supportingText === "string" ? <p>{supportingText}</p> : supportingText}
            <Quality row={row} />
          </div>
        </div>
      )}
    </div>
  );
}

export function CatalogTableHeading({
  label, selection,
}: {
  label?: string;
  selection?: { checked: boolean; mixed: boolean; disabled: boolean; change: (checked: boolean) => void };
}) {
  return (
    <div className="search-table-head">
      <span>{label}</span>
      {selection && (
        <label className="search-bulk">
          <Checkbox label="Select visible tracks" checked={selection.checked} mixed={selection.mixed}
            disabled={selection.disabled} change={event => selection.change(event.target.checked)} />
          <span aria-hidden>Select</span>
        </label>
      )}
    </div>
  );
}

export function CatalogSelectionFooter({
  status, canSubmit, add, downloadLabel = "Add to Downloads",
}: {
  status: string; canSubmit: boolean; add: (destination: Destination) => void; downloadLabel?: string;
}) {
  return (
    <footer className="search-footer">
      <span className="search-status" aria-live="polite">{status}</span>
      <div className="search-footer-actions">
        <Button className="with-icon" disabled={!canSubmit} onClick={() => add("bookmarks")}><Bookmark className="icon" /> Add to Bookmarks</Button>
        <Button className="primary with-icon" disabled={!canSubmit} onClick={() => add("downloads")}><Download className="icon" /> {downloadLabel}</Button>
      </div>
    </footer>
  );
}

export function LoadingRows({ layout }: { layout: "cards" | "table" }) {
  return (
    <>
      <p className="search-status" role="status">Searching Qobuz…</p>
      <ul className={`search-results ${layout}`} aria-hidden>
        {Array.from({ length: layout === "cards" ? 5 : 7 }, (_, index) => (
          <li key={index} className="search-row search-skeleton">
            <span className="search-art" /><span className="search-copy"><span /><span /></span>
          </li>
        ))}
      </ul>
    </>
  );
}
