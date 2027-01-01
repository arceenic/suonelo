"use client";

import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { desktop, errorMessage, type LocalTrackEntry, type LyricsPreview } from "@/lib/desktop";
import { Modal } from "./ui/modal";
import { LyricReader } from "./lyric-reader";
import { Button } from "./ui/primitives";
import { VeilBackground } from "./ui/veil-background";

export interface LyricsModalTarget { jobId: number; fileId: number; title?: string; artist?: string; }
interface LyricsModalProps {
  target: LyricsModalTarget | null; onClose: () => void;
  activeTrack: LocalTrackEntry | null; durationMs: number; onSeek: (positionMs: number) => void;
}

function LyricsModalDialog({ target, onClose, activeTrack, durationMs, onSeek }: {
  target: LyricsModalTarget; onClose: () => void; activeTrack: LocalTrackEntry | null;
  durationMs: number; onSeek: (positionMs: number) => void;
}) {
  const [preview, setPreview] = useState<LyricsPreview | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let active = true;
    setLoading(true); setError(""); setPreview(null);
    void desktop.readTrackLyrics(target.jobId, target.fileId).then(result => {
      if (active) { setPreview(result); setLoading(false); }
    }).catch(failure => {
      if (active) { setError(errorMessage(failure)); setLoading(false); }
    });
    return () => { active = false; };
  }, [target.jobId, target.fileId]);

  const title = preview?.title || target.title || "Lyrics";
  const artist = preview?.artist || target.artist || "";
  const sameTrack = Boolean(activeTrack && activeTrack.jobId === target.jobId && activeTrack.fileId === target.fileId);

  return (
    <Modal className="lyrics-panel" title={title} cancel={onClose} heading={id => (
      <div className="preview-dialog-head">
        <div>
          <h2 id={id}>{title}</h2>
          {artist && <p className="subtitle">{artist}</p>}
        </div>
        <Button className="ghost preview-icon" data-initial-focus aria-label="Close lyrics" onClick={onClose}>
          <X className="icon" aria-hidden />
        </Button>
      </div>
    )}>
      <VeilBackground />
      {loading && <p className="empty" role="status">Loading lyrics…</p>}
      {!loading && error && <p className="notice error" role="alert">{error}</p>}
      {!loading && !error && preview && (
        <LyricReader preview lines={preview.lines} timed={preview.timed} synced={sameTrack}
          durationMs={sameTrack ? durationMs : undefined} onSeek={sameTrack ? onSeek : undefined} />
      )}
    </Modal>
  );
}

export function LyricsModal({ target, onClose, activeTrack, durationMs, onSeek }: LyricsModalProps) {
  if (!target) return null;
  return (
    <LyricsModalDialog key={`${target.jobId}:${target.fileId}`} target={target} onClose={onClose}
      activeTrack={activeTrack} durationMs={durationMs} onSeek={onSeek} />
  );
}
