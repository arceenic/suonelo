"use client";

import { AudioLines, Disc3, Maximize2, X } from "lucide-react";
import dynamic from "next/dynamic";
import { memo, useEffect, useRef, useState, type CSSProperties } from "react";
import { flushSync } from "react-dom";
import type { AudioDeviceDto, PlayerSnapshot } from "@/lib/desktop";
import { prefersReducedMotion } from "@/lib/motion";
import { formatSignalBadge, PlayerTools, Timeline, Transport } from "./player-controls";
import { Button } from "./ui/primitives";

const FullPlayer = dynamic(() => import("./full-player").then(m => m.FullPlayer), { ssr: false });
const preloadFullPlayer = () => { void import("./full-player"); };

function measureTextWidth(el: Element | null): number {
  if (!el || !el.firstChild) return 0;
  const range = document.createRange();
  range.selectNodeContents(el);
  return Math.ceil(Math.min(range.getBoundingClientRect().width, el.getBoundingClientRect().width));
}

function measureCollapse(playerEl: HTMLElement | null): CSSProperties | undefined {
  if (!playerEl) return undefined;
  const shellEl = playerEl.querySelector(".preview-player-shell");
  const gridEl = playerEl.querySelector(".preview-player-grid");
  const nowEl = playerEl.querySelector(".preview-now");
  if (!shellEl || !gridEl || !nowEl) return undefined;
  const shellRect = shellEl.getBoundingClientRect(), gridRect = gridEl.getBoundingClientRect(), nowRect = nowEl.getBoundingClientRect();
  if (shellRect.width <= 0 || gridRect.width <= 0) return undefined;
  const coverEl = nowEl.querySelector(".player-cover-toggle");
  const coverW = coverEl ? coverEl.getBoundingClientRect().width : 42;
  const textW = Math.max(measureTextWidth(nowEl.querySelector(".preview-now-copy strong")), measureTextWidth(nowEl.querySelector(".preview-now-copy small")));
  const gap = parseFloat(getComputedStyle(nowEl).columnGap || getComputedStyle(nowEl).gap) || 10;
  const naturalNowW = Math.ceil(coverW + gap + textW);
  const padX = 22, maxCompactW = Math.min(shellRect.width * 0.86, 344), minCompactW = Math.min(maxCompactW, 244);
  const compactW = Math.max(minCompactW, Math.min(maxCompactW, naturalNowW + padX * 2));
  const expandW = Math.min(shellRect.width, Math.round(compactW * 1.075));
  const maxVisibleNowW = Math.max(coverW + gap + 60, compactW - padX * 2);
  const visibleNowW = Math.min(naturalNowW, maxVisibleNowW), nowMaxW = Math.min(maxVisibleNowW, naturalNowW + 6);
  const dx = (gridRect.left + gridRect.width / 2) - (nowRect.left + visibleNowW / 2);
  const dy = (gridRect.top + gridRect.height / 2) - (nowRect.top + nowRect.height / 2);
  return {
    "--collapse-from-w": `${shellRect.width.toFixed(1)}px`, "--collapse-grid-w": `${gridRect.width.toFixed(1)}px`,
    "--collapse-compact-w": `${compactW.toFixed(1)}px`, "--collapse-expand-w": `${expandW.toFixed(1)}px`,
    "--collapse-now-x": `${dx.toFixed(1)}px`, "--collapse-now-y": `${dy.toFixed(1)}px`,
    "--collapse-now-start-w": `${nowRect.width.toFixed(1)}px`, "--collapse-now-max-w": `${nowMaxW.toFixed(1)}px`,
  } as CSSProperties;
}

interface AudioPlayerBarProps {
  snapshot: PlayerSnapshot; open: boolean; launchFocus: HTMLElement | null;
  devices: AudioDeviceDto[]; refreshDevices: () => void;
  onTogglePause: () => void; onSeek: (ms: number) => void; onNext: () => void; onPrevious: () => void;
  onStop: () => void; onSetVolume: (vol: number, persist?: boolean) => void; onToggleMute: () => void;
  onSetOutput: (device: string | null, bitPerfect: boolean) => void; onBackToDownloads?: () => void;
}

export const AudioPlayerBar = memo(function AudioPlayerBar({
  snapshot, open, launchFocus, devices, refreshDevices,
  onTogglePause, onSeek, onNext, onPrevious, onStop, onSetVolume, onToggleMute, onSetOutput, onBackToDownloads,
}: AudioPlayerBarProps) {
  const [leaving, setLeaving] = useState<PlayerSnapshot | null>(null);
  const [collapseVars, setCollapseVars] = useState<CSSProperties | undefined>(undefined);
  const [host, setHost] = useState<HTMLDivElement | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [reading, setReading] = useState(false);
  const [failedImage, setFailedImage] = useState<string | null>(null);
  const origin = useRef<HTMLElement | null>(null);
  const playerRef = useRef<HTMLElement>(null);
  const transition = useRef<ViewTransition | null>(null);

  const active = open ? snapshot : leaving;
  const closing = !open && leaving !== null;
  const track = active ? (active.queue[active.index] ?? null) : null;

  function animateView(phase: "open" | "close" | "lyrics", change: () => void) {
    if (typeof document.startViewTransition !== "function" || prefersReducedMotion()) {
      change();
      return;
    }
    transition.current?.skipTransition();
    document.documentElement.dataset.playerTransition = phase;
    try {
      const animation = document.startViewTransition(() => flushSync(change));
      transition.current = animation;
      void animation.finished.finally(() => {
        if (transition.current === animation) {
          delete document.documentElement.dataset.playerTransition;
          transition.current = null;
        }
      }).catch(() => undefined);
    } catch {
      delete document.documentElement.dataset.playerTransition;
      change();
    }
  }

  useEffect(() => {
    if (closing) {
      if (launchFocus?.isConnected) launchFocus.focus({ preventScroll: true });
      const delay = prefersReducedMotion() ? 250 : 1080;
      const timer = setTimeout(() => { setLeaving(null); setCollapseVars(undefined); }, delay);
      return () => clearTimeout(timer);
    }
    if (open && leaving) { setLeaving(null); setCollapseVars(undefined); }
  }, [closing, open, leaving, launchFocus]);

  if (!active || !track) return null;

  const playing = active.state === "playing";
  const artwork = track.thumbnail && track.thumbnail !== failedImage ? track.thumbnail : null;

  function dismissToolbar() {
    if (!open) return;
    setExpanded(false);
    setCollapseVars(measureCollapse(playerRef.current));
    setLeaving(snapshot);
    onStop();
  }

  function openPlayer(trigger: HTMLElement | null, lyricsOpen = reading) {
    origin.current = trigger;
    animateView("open", () => { setExpanded(true); setReading(lyricsOpen); });
  }

  function closePlayer() {
    animateView("close", () => { setExpanded(false); onBackToDownloads?.(); });
  }

  return (
    <>
      <section ref={playerRef} className="preview-player" aria-label="Audio player" inert={closing}
        data-closing={closing || undefined} style={closing ? collapseVars : undefined}
        onAnimationEnd={event => {
          if (event.target === event.currentTarget && event.animationName.startsWith("preview-player-dismiss")) {
            setLeaving(null); setCollapseVars(undefined);
          }
        }}>
        <div className="player-popovers" ref={setHost} />
        <div className="preview-player-shell">
          <div className="preview-player-grid">
            <Transport playing={playing} index={active.index} queueLength={active.queue.length}
              onPrevious={onPrevious} onTogglePause={onTogglePause} onNext={onNext} />
            <div className="preview-player-center">
              <div className="preview-now">
                <Button className="ghost player-cover-toggle" aria-label="Open full-screen player"
                  aria-haspopup="dialog" aria-expanded={expanded} title="Open full-screen player"
                  onMouseEnter={preloadFullPlayer} onFocus={preloadFullPlayer}
                  onClick={event => openPlayer(event.currentTarget)}>
                  {artwork ? (
                    <img className="cover" src={artwork} alt="" data-player-shared-art={!expanded || undefined}
                      onError={() => setFailedImage(artwork)} />
                  ) : (
                    <span className="cover placeholder-cover" aria-hidden="true" data-player-shared-art={!expanded || undefined}>
                      <Disc3 className="icon" />
                    </span>
                  )}
                  <span aria-hidden="true"><Maximize2 className="icon" /></span>
                </Button>
                <div className="preview-now-copy">
                  <strong>{track.title}</strong>
                  <small className="dim">{track.artist || track.album}</small>
                </div>
              </div>
              {!expanded && <Timeline durationMs={active.durationMs} onSeek={onSeek} />}
            </div>
            <div className="preview-player-tools">
              <span className="preview-signal-slot">
                <span className="preview-badge">{formatSignalBadge(track, active.signalPath)}</span>
              </span>
              <PlayerTools host={host} devices={devices} refreshDevices={refreshDevices}
                device={active.device} deviceName={active.deviceName}
                pinnedDeviceAbsent={active.pinnedDeviceAbsent}
                pinnedDeviceReconnecting={active.pinnedDeviceReconnecting}
                bitPerfectRequested={active.bitPerfectRequested} signalPath={active.signalPath}
                volume={active.volume} setVolume={onSetVolume} toggleMute={onToggleMute} setOutput={onSetOutput} />
              <Button className="ghost preview-icon" aria-label="Lyrics" title="Lyrics" aria-haspopup="dialog"
                onMouseEnter={preloadFullPlayer} onFocus={preloadFullPlayer}
                onClick={event => openPlayer(event.currentTarget, true)}>
                <AudioLines className="icon" aria-hidden />
              </Button>
              <Button className="ghost preview-icon" aria-label="Close player" title="Stop and close player"
                onClick={dismissToolbar}>
                <X className="icon" aria-hidden />
              </Button>
            </div>
          </div>
        </div>
      </section>
      {expanded && (
        <FullPlayer track={track} durationMs={active.durationMs} playing={playing} index={active.index}
          queueLength={active.queue.length} signalPath={active.signalPath} volume={active.volume}
          device={active.device} deviceName={active.deviceName}
          pinnedDeviceAbsent={active.pinnedDeviceAbsent}
          pinnedDeviceReconnecting={active.pinnedDeviceReconnecting}
          bitPerfectRequested={active.bitPerfectRequested} devices={devices}
          reading={reading} setReading={value => animateView("lyrics", () => setReading(value))}
          onTogglePause={onTogglePause} onSeek={onSeek} onNext={onNext} onPrevious={onPrevious}
          onSetVolume={onSetVolume} onToggleMute={onToggleMute} onSetOutput={onSetOutput}
          refreshDevices={refreshDevices} close={closePlayer} returnFocus={origin} />
      )}
    </>
  );
});
