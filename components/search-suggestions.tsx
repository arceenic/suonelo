import { Clock, Disc3, Music2, UserRound, type LucideIcon } from "lucide-react";
import type { SearchSuggestion, SuggestionKind } from "@/lib/desktop";
import { Button } from "./ui/primitives";

const suggestionIcons: Record<SuggestionKind, LucideIcon> = {
  recent: Clock,
  album: Disc3,
  track: Music2,
  artist: UserRound,
};

const kindLabels: Record<SuggestionKind, string> = {
  recent: "Recent",
  album: "Release",
  track: "Track",
  artist: "Artist",
};

export function Suggestions({
  hints,
  active,
  select,
}: {
  hints: SearchSuggestion[];
  active: number;
  select: (value: string) => void;
}) {
  return (
    <div className="dropdown-popup preview-suggestions" id="preview-search-suggestions" role="listbox" aria-label="Search suggestions">
      {hints.map((hint, index) => {
        const Icon = suggestionIcons[hint.kind];
        return (
          <Button key={`${hint.kind}:${hint.value}:${index}`} className="ghost" id={`preview-suggestion-${index}`}
            role="option" tabIndex={-1} aria-selected={active === index}
            onMouseDown={event => event.preventDefault()} onClick={() => select(hint.value)}>
            <Icon className="icon" aria-hidden />
            <span className="suggestion-copy">
              <strong>{hint.value}</strong>
              {hint.byline && <span className="suggestion-byline"> · {hint.byline}</span>}
            </span>
            <small className="suggestion-kind">{kindLabels[hint.kind]}</small>
          </Button>
        );
      })}
    </div>
  );
}
