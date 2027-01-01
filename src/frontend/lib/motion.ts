import { useCallback, useEffect, useRef, useState, type RefObject } from "react";

export const dialogExitMs = 160;
export const motionOut = "cubic-bezier(.23,1,.32,1)";

export function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export function prepareDialogExit(dialog: HTMLDialogElement | null) {
  if (!dialog) return;
  const frame = getComputedStyle(dialog);
  dialog.style.setProperty("--dialog-exit-transform", frame.transform);
  dialog.style.setProperty("--dialog-exit-opacity", frame.opacity);
  dialog.style.setProperty("--dialog-exit-shade", getComputedStyle(dialog, "::backdrop").opacity);
}

/** Coordinates dialog exit transition with reduced-motion fallback and unmount safety. */
export function useDialogExit(dialog: RefObject<HTMLDialogElement | null>, close: () => void, blocked = false) {
  const [leaving, setLeaving] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const blockedRef = useRef(blocked);
  blockedRef.current = blocked;

  useEffect(() => () => clearTimeout(timer.current), []);

  const dismiss = useCallback(() => {
    if (blockedRef.current || timer.current !== undefined) return;
    if (prefersReducedMotion()) {
      close();
      return;
    }
    prepareDialogExit(dialog.current);
    setLeaving(true);
    timer.current = setTimeout(() => {
      timer.current = undefined;
      setLeaving(false);
      close();
    }, dialogExitMs);
  }, [close, dialog]);

  return { leaving, dismiss };
}
