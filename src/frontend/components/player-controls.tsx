"use client";

import { Popover } from "@base-ui/react/popover";
import { Pause, Play, SkipBack, SkipForward, Speaker, Volume2, VolumeX } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState, type ComponentProps, type CSSProperties } from "react";
import type { AudioDeviceDto, LocalTrackEntry, SignalPathDto } from "@/lib/desktop";
import { formatTimeMs, usePositionMs, useRestartThreshold } from "@/lib/use-audio-player";
import { AnimatedSelect } from "./ui/animated-select";
import { Button, SettingSwitch } from "./ui/primitives";

const SYSTEM_DEFAULT = "__system_default__";
const bounce = "linear(0, .11 8%, .35 17%, .63 27%, .87 38%, 1.01 49%, 1.10 61%, 1.12 69%, 1.08 80%, 1.03 92%, 1)";

function springPress(element: HTMLElement | null, from: number, to: number) {
  if (!element || typeof element.animate !== "function" || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  if (element.getAnimations().some(animation => animation.id === "player-press")) return;
  const keyframes: Keyframe[] = to === 1 ? [{ scale: from, easing: bounce }, { scale: 1 }] : [{ scale: from }, { scale: to, offset: 0.18, easing: bounce }, { scale: 1 }];
  const animation = element.animate(keyframes, { duration: 360 });
  animation.id = "player-press";
}

interface PlayerRangeProps extends Omit<ComponentProps<"input">, "type" | "min" | "max" | "value"> {
  value: number; max: number; bouncy?: boolean;
}

function PlayerRange({ value, max, bouncy, onChange, onPointerDown, ...props }: PlayerRangeProps) {
  const thumb = useRef<HTMLSpanElement>(null);
  const progress = max > 0 ? Math.min(1, Math.max(0, value / max)) : 0;
  return (
    <span className="player-range" style={{ "--range-progress": `${progress * 100}%` } as CSSProperties}>
      <span className="player-range-rail" aria-hidden="true">
        <span className="player-range-fill" />
        <span className="player-range-thumb" ref={thumb} />
      </span>
      <input {...props} type="range" min={0} max={max} value={Math.min(max, Math.max(0, value))}
        onPointerDown={e => { onPointerDown?.(e); if (bouncy) springPress(thumb.current, 1, 1.3); }}
        onChange={e => { if (bouncy) springPress(thumb.current, 1, 1.26); onChange?.(e); }} />
    </span>
  );
}

export function PlayerVolume({ volume, setVolume, mute, locked }: {
  volume: number; setVolume: (percent: number, persist?: boolean) => void; mute: () => void; locked: boolean;
}) {
  const id = useId(), control = useRef<HTMLDivElement>(null), speaker = useRef<HTMLButtonElement>(null), hoverDismissed = useRef(false);
  const draggingRef = useRef(false), latestPercent = useRef(volume);
  const [hovered, setHovered] = useState(false), [activated, setActivated] = useState(false), [dragging, setDragging] = useState(false);
  const open = !locked && (hovered || activated || dragging);
  const label = locked ? "Volume controlled by audio device" : !open ? "Volume" : volume ? "Mute" : "Unmute";

  useEffect(() => {
    if (!draggingRef.current) latestPercent.current = volume;
  }, [volume]);

  useEffect(() => {
    if (!activated) return;
    const dismiss = (e: PointerEvent) => { if (e.target instanceof Node && !control.current?.contains(e.target)) setActivated(false); };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [activated]);

  function finishDrag() {
    if (!draggingRef.current) return;
    draggingRef.current = false;
    setDragging(false);
    setVolume(latestPercent.current, true);
  }

  return (
    <div className="player-volume" ref={control} data-open={open || undefined} title={locked ? label : undefined}
      onPointerEnter={e => { if (e.pointerType === "mouse" && !locked && !hoverDismissed.current) setHovered(true); }}
      onPointerLeave={() => { hoverDismissed.current = false; setHovered(false); }}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) setActivated(false); }}
      onKeyDown={e => {
        if (e.key !== "Escape" || !open) return;
        e.preventDefault(); e.stopPropagation();
        hoverDismissed.current = hovered; speaker.current?.focus({ preventScroll: true });
        setHovered(false); setActivated(false);
      }}>
      <Button className="ghost preview-icon" ref={speaker} disabled={locked} aria-label={label} title={label}
        aria-controls={id} aria-expanded={open} onClick={() => open ? mute() : setActivated(true)}>
        {volume ? <Volume2 className="icon" aria-hidden /> : <VolumeX className="icon" aria-hidden />}
      </Button>
      <div className="player-volume-track" id={id} inert={!open} aria-hidden={!open}>
        <PlayerRange max={100} step={1} value={volume} aria-label="Playback volume" aria-valuetext={`${volume}%`}
          onChange={e => {
            const pct = e.currentTarget.valueAsNumber;
            latestPercent.current = pct;
            setVolume(pct, !draggingRef.current);
          }}
          onPointerDown={e => { e.currentTarget.setPointerCapture(e.pointerId); draggingRef.current = true; setDragging(true); }}
          onPointerUp={e => {
            if (e.pointerType === "mouse") setHovered(Boolean(control.current?.contains(document.elementFromPoint(e.clientX, e.clientY))));
            finishDrag();
          }}
          onLostPointerCapture={finishDrag}
          onKeyDown={e => { if (e.key !== "Escape" && e.key !== "Tab") setActivated(true); }} />
      </div>
    </div>
  );
}

interface PlayerToolsProps {
  host: HTMLElement | null; devices: AudioDeviceDto[]; refreshDevices: () => void;
  device: string | null; deviceName?: string | null; pinnedDeviceAbsent?: boolean; pinnedDeviceReconnecting?: boolean;
  bitPerfectRequested: boolean; signalPath: SignalPathDto;
  volume: number; setVolume: (vol: number, persist?: boolean) => void; toggleMute: () => void;
  setOutput: (device: string | null, bitPerfect: boolean) => void;
}

export function PlayerTools({
  host, devices, refreshDevices, device, deviceName, pinnedDeviceAbsent, pinnedDeviceReconnecting,
  bitPerfectRequested, signalPath, volume, setVolume, toggleMute, setOutput,
}: PlayerToolsProps) {
  const unityGain = signalPath.session?.unityGain ?? false;
  const hardwareVolume = signalPath.session?.hardwareVolumeControl ?? false;
  const exclusiveActive = signalPath.session?.access === "exclusive";
  const activeSessionDevice = signalPath.session?.deviceId
    ? devices.find(item => item.id === signalPath.session?.deviceId)
    : undefined;
  const defaultDevice = devices.find(item => item.isDefault)
    ?? (!device || pinnedDeviceAbsent ? activeSessionDevice : undefined);
  const resolvedDevice = !device || pinnedDeviceAbsent
    ? defaultDevice
    : devices.find(item => item.id === device) ?? defaultDevice;
  const exclusiveSupported = exclusiveActive
    ? true
    : devices.length === 0
      ? true
      : (resolvedDevice?.supportsExclusive ?? false);
  const switchDescription = exclusiveSupported
    ? "Send music directly to the audio device. Other apps may be silent while it’s in use."
    : (() => {
      const base = resolvedDevice?.exclusiveUnavailableReason
        ?? "This audio device doesn’t support bit-perfect playback. Using shared mode.";
      return bitPerfectRequested
        ? `${base} Exclusive Mode is saved and will turn back on automatically for a supported device.`
        : base;
    })();
  const items = useMemo(() => {
    const list = [{ value: SYSTEM_DEFAULT, label: "System default" }, ...devices.map(item => ({ value: item.id, label: item.name }))];
    if (device && !devices.some(item => item.id === device)) list.push({ value: device, label: deviceName || "Pinned device" });
    return list;
  }, [devices, device, deviceName]);
  const statusTitle = pinnedDeviceReconnecting ? "Output reconnecting"
    : exclusiveActive ? "Exclusive output active"
      : signalPath.session ? "Shared output active" : "Output inactive";
  const statusDetail = pinnedDeviceReconnecting
    ? `Reconnecting to ${deviceName || "pinned device"}…`
    : signalPath.fallbackReason ?? (exclusiveActive
      ? `${signalModeLabel(signalPath)}. ${hardwareVolume ? "Hardware DAC volume active." : unityGain ? "Adjust volume on your audio device." : ""}`
      : signalPath.session
        ? (signalPath.session.fallbackToSystemDefault
          ? `${deviceName || "Pinned device"} disconnected. Playing on System default.`
          : "Sound is mixed with other apps.")
        : (!exclusiveSupported ? "Play a track to open the output in shared mode." : "Play a track to open the output."));

  return (
    <>
      <Popover.Root modal={false} onOpenChange={open => { if (open) refreshDevices(); }}>
        <Popover.Trigger render={<Button className="ghost preview-icon" aria-label="Audio output" title="Audio output" />}>
          <Speaker className="icon" aria-hidden />
        </Popover.Trigger>
        {host && (
          <Popover.Portal container={host}>
            <Popover.Positioner className="dropdown-position player-output-position" side="top" align="end"
              positionMethod="fixed" sideOffset={12} collisionPadding={12}>
              <Popover.Popup className="dropdown-popup preview-output" initialFocus={method => method === "keyboard"}>
                <Popover.Title className="player-output-title">Audio output</Popover.Title>
                <AnimatedSelect label="Output device" value={device ?? SYSTEM_DEFAULT} items={items} modal={false}
                  change={next => setOutput(next === SYSTEM_DEFAULT ? null : next, bitPerfectRequested)} />
                <SettingSwitch name="bitPerfect" label="Bit-perfect (Exclusive)" description={switchDescription}
                  checked={exclusiveSupported ? bitPerfectRequested : false} disabled={!exclusiveSupported}
                  change={checked => setOutput(device, checked)} />
                <p className="player-output-status" role="status">
                  <strong>{statusTitle}</strong>
                  <span>{statusDetail}</span>
                </p>
              </Popover.Popup>
            </Popover.Positioner>
          </Popover.Portal>
        )}
      </Popover.Root>
      <PlayerVolume volume={Math.round(volume * 100)} setVolume={(pct, persist) => setVolume(pct / 100, persist)} mute={toggleMute} locked={unityGain && !hardwareVolume} />
    </>
  );
}

export function Transport({ playing, index, queueLength, onPrevious, onTogglePause, onNext }: {
  playing: boolean; index: number; queueLength: number; onPrevious: () => void; onTogglePause: () => void; onNext: () => void;
}) {
  const canRestart = useRestartThreshold(index === 0);
  return (
    <div className="preview-transport" role="group" aria-label="Playback controls">
      <Button className="ghost preview-icon" aria-label="Previous track" disabled={index === 0 && !canRestart}
        onClick={e => { springPress(e.currentTarget, 0.87, 1); onPrevious(); }}>
        <SkipBack className="icon" aria-hidden />
      </Button>
      <Button className="primary preview-icon player-pause" aria-label={playing ? "Pause playback" : "Resume playback"}
        onClick={e => { springPress(e.currentTarget, 0.87, 1); onTogglePause(); }}>
        {playing ? <Pause className="icon" aria-hidden /> : <Play className="icon" aria-hidden />}
      </Button>
      <Button className="ghost preview-icon" aria-label="Next track" disabled={index >= queueLength - 1}
        onClick={e => { springPress(e.currentTarget, 0.87, 1); onNext(); }}>
        <SkipForward className="icon" aria-hidden />
      </Button>
    </div>
  );
}

export function Timeline({ durationMs, onSeek }: { durationMs: number; onSeek: (ms: number) => void }) {
  const positionMs = usePositionMs();
  const [draftMs, setDraftMs] = useState<number | null>(null);
  const draggingRef = useRef(false);
  const draftRef = useRef<number | null>(null);
  const max = Math.max(0, durationMs);
  const shown = draftMs ?? positionMs;
  const clamped = max > 0 ? Math.min(max, Math.max(0, shown)) : 0;

  function commitDrag() {
    if (!draggingRef.current) return;
    draggingRef.current = false;
    const target = draftRef.current;
    draftRef.current = null;
    setDraftMs(null);
    if (target !== null) onSeek(target);
  }

  return (
    <div className="player-timeline">
      <time>{formatTimeMs(clamped)}</time>
      <PlayerRange max={max} value={clamped} step={100} aria-label="Playback position" bouncy
        aria-valuetext={`${formatTimeMs(clamped)} of ${formatTimeMs(max)}`}
        onPointerDown={e => {
          e.currentTarget.setPointerCapture(e.pointerId);
          draggingRef.current = true;
        }}
        onChange={e => {
          const next = e.currentTarget.valueAsNumber;
          if (draggingRef.current) {
            draftRef.current = next;
            setDraftMs(next);
          } else {
            onSeek(next);
          }
        }}
        onPointerUp={commitDrag}
        onLostPointerCapture={commitDrag} />
      <time>{formatTimeMs(max)}</time>
    </div>
  );
}

function signalModeLabel(signalPath: SignalPathDto): string {
  const session = signalPath.session;
  if (!session) return "Output unknown";
  if (session.access === "shared") return "Shared";
  if (session.outcome === "exact" && session.acceptedFormat !== null && session.formatEvidence === "observed"
    && session.unityGain && session.processing.length === 0) {
    return session.decoderExactCapable ? "Bit-perfect" : "Exclusive";
  }
  return session.outcome === "converted" ? "Converted exclusive" : "Exclusive, format unverified";
}

function formatPcm(depth: number | null | undefined, hz: number | null | undefined): string {
  return [depth ? `${depth}-bit` : null, hz ? `${Number((hz / 1000).toFixed(1))} kHz` : null]
    .filter(Boolean).join(" / ") || "Unknown";
}

export function formatSignalBadge(track: LocalTrackEntry, signalPath: SignalPathDto): string {
  const source = track.isPreview ? "MP3 preview" : formatPcm(signalPath.bitDepth ?? track.bitDepth, signalPath.sampleRate ?? track.sampleRate);
  return `${source} · ${signalModeLabel(signalPath)}`;
}

export function Signal({ track, signalPath }: { track: LocalTrackEntry; signalPath: SignalPathDto }) {
  const session = signalPath.session;
  const source = track.isPreview ? "MP3 preview" : formatPcm(signalPath.bitDepth ?? track.bitDepth, signalPath.sampleRate ?? track.sampleRate);
  const outputFormat = session?.physicalFormat ?? session?.acceptedFormat;
  const output = outputFormat ? formatPcm(outputFormat.validBits, outputFormat.sampleRate) : "Unknown";
  return (
    <dl className="player-signal" aria-label="Audio format">
      <div>
        <dt>Source</dt>
        <dd>{source}</dd>
      </div>
      <div>
        <dt>Output<span className="player-signal-mode">{signalModeLabel(signalPath)}</span></dt>
        <dd>{output}</dd>
      </div>
    </dl>
  );
}
