"use client";

import { useEffect, useRef, useState } from "react";
import type { LyricsLine } from "@/lib/desktop";
import { prefersReducedMotion } from "@/lib/motion";
import { formatTimeMs, usePositionSelector } from "@/lib/use-audio-player";
import { Button, SettingSwitch } from "./ui/primitives";

const AUTO_SCROLL_KEY = "suonelo:lyrics-auto-scroll";
const SCROLL_KEYS = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End"]);
let autoScrollPreference = typeof window === "undefined" ? true : (() => {
  try { return window.localStorage.getItem(AUTO_SCROLL_KEY) !== "false"; } catch { return true; }
})();

function findActiveLine(lines: LyricsLine[], positionMs: number): number {
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const startMs = lines[i].startMs;
    if (startMs !== null && startMs <= positionMs) return i;
  }
  return -1;
}

interface LyricReaderProps {
  lines: LyricsLine[]; timed: boolean; synced?: boolean; positionMs?: number;
  durationMs?: number; onSeek?: (positionMs: number) => void; focusPoint?: number; preview?: boolean;
}

export function LyricReader({
  lines, timed, synced = false, positionMs: positionProp, durationMs, onSeek, focusPoint = 0.5, preview = false,
}: LyricReaderProps) {
  const followable = Boolean(synced && timed);
  const liveActive = usePositionSelector(
    ms => findActiveLine(lines, ms),
    -1,
    followable && positionProp === undefined,
  );
  const active = followable ? (positionProp !== undefined ? findActiveLine(lines, positionProp) : liveActive) : -1;
  const [autoScroll, setAutoScroll] = useState(preview || autoScrollPreference);
  const [browsing, setBrowsing] = useState(false);
  const list = useRef<HTMLOListElement>(null);
  const manual = useRef<ReturnType<typeof setTimeout>>(undefined);
  const first = useRef(true);

  const stopScroll = () => list.current?.scrollTo({ top: list.current.scrollTop, behavior: "instant" });
  function toggleScroll(next: boolean) {
    autoScrollPreference = next;
    try { window.localStorage.setItem(AUTO_SCROLL_KEY, String(next)); } catch { /* ignore */ }
    setAutoScroll(next); setBrowsing(false); clearTimeout(manual.current);
    if (!next) stopScroll();
  }

  useEffect(() => {
    if (!autoScroll || !followable || browsing || active < 0) return;
    const frame = requestAnimationFrame(() => {
      const box = list.current, line = box?.children[active];
      if (!box || !(line instanceof HTMLElement)) return;
      const instant = first.current || prefersReducedMotion();
      first.current = false;
      box.scrollTo({ top: line.offsetTop + line.offsetHeight / 2 - box.clientHeight * focusPoint, behavior: instant ? "instant" : "smooth" });
    });
    return () => cancelAnimationFrame(frame);
  }, [active, autoScroll, followable, browsing, focusPoint]);

  useEffect(() => () => clearTimeout(manual.current), []);

  function pauseFollow() {
    if (!autoScroll || !followable) return;
    if (!browsing) stopScroll();
    setBrowsing(true); clearTimeout(manual.current);
    manual.current = setTimeout(() => setBrowsing(false), 4000);
  }

  if (!lines.length) return <p className="empty">No lyrics were found for this track.</p>;

  return (
    <>
      {!preview && (
        <div className="lyrics-tools">
          <SettingSwitch name="lyricsAutoScroll" label="Auto-scroll"
            description="Keep the current line in view during playback." checked={autoScroll} change={toggleScroll} />
        </div>
      )}
      <ol ref={list} className="lyrics-lines" data-follow={followable || undefined}
        data-browsing={(browsing || !autoScroll) || undefined} tabIndex={0} aria-label="Song lyrics"
        onWheel={pauseFollow} onTouchMove={pauseFollow}
        onPointerDown={e => { if (e.target === e.currentTarget) pauseFollow(); }}
        onKeyDown={e => { if (SCROLL_KEYS.has(e.key)) pauseFollow(); }}>
        {lines.map((item, index) => {
          const startMs = item.startMs;
          const canSeek = Boolean(followable && onSeek && startMs !== null && (!durationMs || durationMs <= 0 || startMs < durationMs));
          const content = (
            <>
              {preview && startMs !== null && <time className="lyric-time" dateTime={`PT${Math.floor(startMs / 1000)}S`}>{formatTimeMs(startMs)}</time>}
              <span className="lyric-words">{item.text}</span>
            </>
          );
          return (
            <li key={index} aria-current={active === index || undefined} data-near={(active >= 0 && Math.abs(index - active) === 1) || undefined}>
              {canSeek && startMs !== null ? (
                <Button className="ghost lyric-line" aria-label={`Jump to line: ${item.text}`}
                  onClick={() => { clearTimeout(manual.current); setBrowsing(false); onSeek?.(startMs); }}>
                  {content}
                </Button>
              ) : <span className="lyric-line">{content}</span>}
            </li>
          );
        })}
      </ol>
      {followable && onSeek && <p className="dim lyrics-hint">Select a line to jump to that part of the song.</p>}
    </>
  );
}
