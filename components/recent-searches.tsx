import { Clock, X } from "lucide-react";
import { useId, type MouseEvent } from "react";
import { Button } from "./ui/primitives";

export function RecentBadges({
  entries,
  select,
  remove,
  clear,
  focusSearch,
}: {
  entries: string[];
  select: (entry: string) => void;
  remove: (entry: string) => void;
  clear: () => void;
  focusSearch: () => void;
}) {
  const heading = useId();

  function removeEntry(event: MouseEvent<HTMLButtonElement>, entry: string) {
    const chip = event.currentTarget.closest("li");
    const next = chip?.nextElementSibling ?? chip?.previousElementSibling;
    const fallback = next?.querySelector<HTMLButtonElement>(".recent-remove");
    if (fallback) fallback.focus({ preventScroll: true });
    else focusSearch();
    remove(entry);
  }

  return (
    <section className="recent-searches" aria-labelledby={heading}>
      <h3 id={heading}>{entries.length ? "Recent searches" : "No recent searches"}</h3>
      {entries.length ? (
        <>
          <ul className="recent-list">
            {entries.map(entry => (
              <li key={entry} className="recent-badge">
                <Button className="ghost recent-run" onClick={() => select(entry)}>
                  <Clock className="icon" aria-hidden />
                  <span>{entry}</span>
                </Button>
                <Button className="ghost recent-remove" aria-label={`Remove ${entry} from recent searches`}
                  onClick={event => removeEntry(event, entry)}>
                  <X className="icon" aria-hidden />
                </Button>
              </li>
            ))}
          </ul>
          <Button className="ghost recent-clear" aria-label="Clear recent searches"
            onClick={() => { focusSearch(); clear(); }}>
            Clear recent
          </Button>
        </>
      ) : (
        <p className="dim">Search for music and press Enter to find your search here later.</p>
      )}
    </section>
  );
}
