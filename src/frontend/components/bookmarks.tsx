import { Download, RotateCw, Trash2 } from "lucide-react";
import { memo } from "react";
import type { Bookmark, BookmarkScope } from "@/lib/desktop";
import { Release } from "./library-actions";
import { Button, interactiveTarget } from "./ui/primitives";

export const Bookmarks = memo(function Bookmarks({
  bookmarks, selected, toggle, deselect, download, remove, clear, retry,
}: {
  bookmarks: Bookmark[]; selected: Set<number>; toggle: (id: number) => void; deselect: () => void;
  download: (scope: BookmarkScope) => void; remove: (ids: number[]) => void; clear: () => void; retry: (id: number) => void;
}) {
  return (
    <section className="panel" aria-label="Saved links" data-motion-surface>
      <div className="toolbar">
        <Button className="with-icon" disabled={!selected.size} onClick={() => download({ kind: "selected", ids: [...selected] })}>
          <Download className="icon" aria-hidden /> Download selected
        </Button>
        <Button className="with-icon" disabled={!selected.size} onClick={() => remove([...selected])}>
          <Trash2 className="icon" aria-hidden /> Remove selected
        </Button>
        <Button className="with-icon" disabled={!bookmarks.length} onClick={() => download({ kind: "all" })}>
          <Download className="icon" aria-hidden /> Download all
        </Button>
        <Button className="ghost" disabled={!selected.size} onClick={deselect}>Deselect all</Button>
        <Button className="danger with-icon" disabled={!bookmarks.length} onClick={clear}>
          <Trash2 className="icon" aria-hidden /> Clear all
        </Button>
      </div>
      {bookmarks.map(bookmark => {
        const name = bookmark.albumName || bookmark.title || bookmark.url;
        const depth = bookmark.bitDepth ? `${bookmark.bitDepth}-bit` : "";
        const rate = bookmark.samplingRate ? `${bookmark.samplingRate >= 1000 ? bookmark.samplingRate / 1000 : bookmark.samplingRate} kHz` : "";
        return (
          <article className="bookmark" key={bookmark.id} onClick={event => { if (!interactiveTarget(event.target)) toggle(bookmark.id); }}>
            <input type="checkbox" aria-label={`Select ${name}`} checked={selected.has(bookmark.id)} onChange={() => toggle(bookmark.id)} />
            <div className="release">
              <Release title={name} subtitle={[bookmark.albumArtist, bookmark.url].filter(Boolean).join(" · ")} url={bookmark.url}
                thumbnail={bookmark.thumbnail} resourceKind={bookmark.resourceKind} />
            </div>
            <span className="quality">{[depth, rate].filter(Boolean).join(" / ") || "—"}</span>
            <Button className="with-icon" onClick={() => download({ kind: "single", id: bookmark.id })}>
              <Download className="icon" aria-hidden /> Download
            </Button>
            {bookmark.reason && (
              <div className="bookmark-warning notice">
                <span>{bookmark.reason}</span>
                <Button className="with-icon" onClick={() => retry(bookmark.id)}><RotateCw className="icon" aria-hidden /> Retry</Button>
              </div>
            )}
          </article>
        );
      })}
      {!bookmarks.length && <p className="empty">No saved links.</p>}
    </section>
  );
});
