import { Popover } from "@base-ui/react/popover";
import { ChevronDown } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { SearchGenre } from "@/lib/desktop";
import { Button } from "./primitives";
import { usePopupStagger } from "./use-popup-stagger";

interface GenreFilterProps {
  genres: SearchGenre[];
  labels: Map<number, string>;
  selected: number[];
  change: (ids: number[]) => void;
  open: boolean;
  setOpen: (open: boolean) => void;
  disabled?: boolean;
  portal?: RefObject<HTMLElement | null>;
  boundary?: Element | null;
  triggerRef?: RefObject<HTMLButtonElement | null>;
}

function GenreBadges({
  genres, labels, selected, change, open,
}: {
  genres: SearchGenre[];
  labels: Map<number, string>;
  selected: number[];
  change: (ids: number[]) => void;
  open: boolean;
}) {
  const list = useRef<HTMLDivElement>(null);
  const selectedSet = useMemo(() => new Set(selected), [selected]);
  usePopupStagger(list, "button", open);
  return (
    <div ref={list} className="search-genre-badges" role="group" aria-label="Genres">
      {genres.map(genre => {
        const pressed = selectedSet.has(genre.id);
        return (
          <Button key={genre.id} aria-pressed={pressed}
            title={(genre.storefrontPath ?? genre.path).slice().reverse().map(id => labels.get(id)).filter(Boolean).join(" › ")}
            onClick={() => change(pressed ? selected.filter(id => id !== genre.id) : [...selected, genre.id])}>
            {genre.label}
          </Button>
        );
      })}
      {!genres.length && <p className="dim" role="status">No matching genres.</p>}
    </div>
  );
}

export function GenreFilter({
  genres, labels, selected, change, open, setOpen, disabled, portal, boundary, triggerRef,
}: GenreFilterProps) {
  const localTrigger = useRef<HTMLButtonElement>(null);
  const trigger = triggerRef ?? localTrigger;
  const input = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState("");
  const [term, setTerm] = useState("");

  useEffect(() => {
    if (!open) {
      setDraft("");
      setTerm("");
      return;
    }
    const timer = setTimeout(() => setTerm(draft.trim().toLowerCase()), 250);
    return () => clearTimeout(timer);
  }, [open, draft]);

  const visible = useMemo(
    () => !open || !term ? genres : genres.filter(genre => genre.label.toLowerCase().includes(term)),
    [open, term, genres],
  );
  const all = !selected.length || selected.length === genres.length;
  const label = all ? "Any genre" : selected.length === 1 ? (labels.get(selected[0]) ?? "1 genre") : `${selected.length} genres`;

  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger className="search-field dropdown-trigger genre-trigger" ref={trigger}
        aria-label="Genre filter" aria-description={label} disabled={disabled}>
        <span>{label}</span>
        <ChevronDown className="icon" aria-hidden />
      </Popover.Trigger>
      <Popover.Portal container={portal}>
        <Popover.Positioner className="dropdown-position" sideOffset={5} align="end"
          collisionPadding={8} collisionBoundary={boundary ?? undefined}>
          <Popover.Popup className="search-filter-menu" initialFocus={input} finalFocus={trigger} aria-label="Genres">
            <input ref={input} type="search" aria-label="Search genres" placeholder="Search genres"
              value={draft} onChange={event => setDraft(event.currentTarget.value)} />
            <div className="search-filter-head">
              <Button onClick={() => change(genres.map(genre => genre.id))}>Select all</Button>
              <Button onClick={() => change([])}>Deselect all</Button>
            </div>
            {open && <GenreBadges open={open} genres={visible} labels={labels} selected={selected} change={change} />}
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}
