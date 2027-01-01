"use client";

import { AudioLines, Disc3, X } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { desktop, errorMessage, type AudioDeviceDto, type LocalTrackEntry, type LyricsPreview, type SignalPathDto } from "@/lib/desktop";
import { LyricReader } from "./lyric-reader";
import { PlayerTools, Signal, Timeline, Transport } from "./player-controls";
import { Button } from "./ui/primitives";
import { VeilBackground } from "./ui/veil-background";

const embeddedArtworkCache = new Map<string, { url: string | null; bytes: number }>();
const MAX_EMBEDDED_CACHE = 8;
const MAX_EMBEDDED_CACHE_BYTES = 12 * 1024 * 1024;
let embeddedArtworkBytes = 0;

function storeEmbeddedArtwork(key: string, url: string | null) {
  const existing = embeddedArtworkCache.get(key);
  if (existing) {
    embeddedArtworkBytes -= existing.bytes;
    embeddedArtworkCache.delete(key);
  }
  const bytes = url ? url.length : 0;
  if (bytes > MAX_EMBEDDED_CACHE_BYTES) return;
  while (embeddedArtworkCache.size >= MAX_EMBEDDED_CACHE || embeddedArtworkBytes + bytes > MAX_EMBEDDED_CACHE_BYTES) {
    const oldest = embeddedArtworkCache.entries().next().value;
    if (!oldest) break;
    embeddedArtworkCache.delete(oldest[0]);
    embeddedArtworkBytes -= oldest[1].bytes;
  }
  embeddedArtworkCache.set(key, { url, bytes });
  embeddedArtworkBytes += bytes;
}

interface FullPlayerProps {
  track: LocalTrackEntry; durationMs: number; playing: boolean; index: number; queueLength: number;
  signalPath: SignalPathDto; volume: number; device: string | null; deviceName?: string | null;
  pinnedDeviceAbsent?: boolean; pinnedDeviceReconnecting?: boolean; bitPerfectRequested: boolean;
  devices: AudioDeviceDto[]; reading: boolean; setReading: (value: boolean) => void;
  onTogglePause: () => void; onSeek: (ms: number) => void; onNext: () => void; onPrevious: () => void;
  onSetVolume: (vol: number, persist?: boolean) => void; onToggleMute: () => void;
  onSetOutput: (device: string | null, bitPerfect: boolean) => void;
  refreshDevices: () => void; close: () => void; returnFocus: RefObject<HTMLElement | null>;
}

export function FullPlayer({
  track, durationMs, playing, index, queueLength, signalPath, volume, device, deviceName,
  pinnedDeviceAbsent, pinnedDeviceReconnecting, bitPerfectRequested,
  devices, reading, setReading, onTogglePause, onSeek, onNext, onPrevious,
  onSetVolume, onToggleMute, onSetOutput, refreshDevices, close, returnFocus,
}: FullPlayerProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const [host, setHost] = useState<HTMLDivElement | null>(null);
  const [failedImage, setFailedImage] = useState<string | null>(null);
  const trackKey = `${track.jobId}:${track.fileId}`;
  const [embeddedArt, setEmbeddedArt] = useState<{ key: string; url: string | null } | null>(() => (
    embeddedArtworkCache.has(trackKey) ? { key: trackKey, url: embeddedArtworkCache.get(trackKey)?.url ?? null } : null
  ));
  const [lyrics, setLyrics] = useState<LyricsPreview | null>(null);
  const [lyricsLoading, setLyricsLoading] = useState(false);
  const [lyricsError, setLyricsError] = useState("");
  const titleId = useId();
  const lyricsId = useId();

  useLayoutEffect(() => {
    const element = dialog.current;
    if (!element) return;
    if (!element.open) element.showModal();
    closeButton.current?.focus({ preventScroll: true });
    return () => {
      if (element.open) element.close();
      if (returnFocus.current?.isConnected) returnFocus.current.focus({ preventScroll: true });
    };
  }, [returnFocus]);

  useEffect(() => {
    const key = `${track.jobId}:${track.fileId}`;
    if (embeddedArtworkCache.has(key)) {
      setEmbeddedArt({ key, url: embeddedArtworkCache.get(key)?.url ?? null });
      return;
    }
    let active = true;
    void desktop.playerTrackArtwork(track.jobId, track.fileId).then(url => {
      storeEmbeddedArtwork(key, url);
      if (active) setEmbeddedArt({ key, url });
    }).catch(() => {
      if (active) setEmbeddedArt({ key, url: null });
    });
    return () => { active = false; };
  }, [track.jobId, track.fileId]);

  useEffect(() => {
    if (!reading) return;
    let active = true;
    setLyricsLoading(true);
    setLyricsError("");
    setLyrics(null);
    void desktop.readTrackLyrics(track.jobId, track.fileId).then(result => {
      if (!active) return;
      setLyrics(result);
      setLyricsLoading(false);
    }).catch(failure => {
      if (!active) return;
      setLyricsError(errorMessage(failure));
      setLyricsLoading(false);
    });
    return () => { active = false; };
  }, [reading, track.jobId, track.fileId]);

  const preferredArtwork = embeddedArt?.key === trackKey && embeddedArt.url ? embeddedArt.url : track.thumbnail;
  const artwork = preferredArtwork && preferredArtwork !== failedImage ? preferredArtwork : null;

  return (
    <dialog className="full-player" aria-labelledby={titleId} ref={dialog} data-reading={reading}
      onCancel={event => { event.preventDefault(); close(); }}>
      <VeilBackground />
      <div className="player-popovers" ref={setHost} />
      <header className="full-player-header">
        <Button className="ghost full-player-close" ref={closeButton} onClick={close}
          aria-label="Back to Downloads" title="Back to Downloads">
          <X className="icon" aria-hidden />
          <span>Back to Downloads</span>
        </Button>
      </header>
      <div className="full-player-stage">
        <section className="full-player-deck" aria-labelledby={titleId}>
          {artwork ? (
            <img className="full-player-art" src={artwork} alt="" data-player-shared-art=""
              onError={() => setFailedImage(artwork)} />
          ) : (
            <div className="full-player-art placeholder-cover" aria-hidden="true" data-player-shared-art="">
              <Disc3 className="icon" />
            </div>
          )}
          <div className="full-player-copy">
            <h1 id={titleId}>{track.title}</h1>
            {track.artist && <p>{track.artist}</p>}
          </div>
          <Timeline durationMs={durationMs} onSeek={onSeek} />
          <div className="full-player-controls">
            <Transport playing={playing} index={index} queueLength={queueLength}
              onPrevious={onPrevious} onTogglePause={onTogglePause} onNext={onNext} />
            <div className="preview-player-tools">
              <PlayerTools host={host} devices={devices} refreshDevices={refreshDevices}
                device={device} deviceName={deviceName}
                pinnedDeviceAbsent={pinnedDeviceAbsent}
                pinnedDeviceReconnecting={pinnedDeviceReconnecting}
                bitPerfectRequested={bitPerfectRequested} signalPath={signalPath}
                volume={volume} setVolume={onSetVolume} toggleMute={onToggleMute} setOutput={onSetOutput} />
              <Button className="ghost preview-icon" aria-label="Lyrics"
                title={reading ? "Hide lyrics" : "Show lyrics"} aria-pressed={reading}
                aria-controls={reading ? lyricsId : undefined} onClick={() => setReading(!reading)}>
                <AudioLines className="icon" aria-hidden />
              </Button>
            </div>
          </div>
          <Signal track={track} signalPath={signalPath} />
        </section>
        {reading && (
          <section className="full-player-lyrics" id={lyricsId} aria-label="Lyrics">
            {lyricsLoading && <p className="empty" role="status">Loading lyrics…</p>}
            {!lyricsLoading && lyricsError && <p className="notice error" role="alert">{lyricsError}</p>}
            {!lyricsLoading && !lyricsError && lyrics && (
              <LyricReader key={`${track.jobId}:${track.fileId}`} lines={lyrics.lines} timed={lyrics.timed}
                synced durationMs={durationMs} onSeek={onSeek} focusPoint={0.38} />
            )}
          </section>
        )}
      </div>
    </dialog>
  );
}
