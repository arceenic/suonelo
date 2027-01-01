import { useEffect, useId, useRef, type ReactNode, type RefObject } from "react";

export function Modal({ title, description, children, cancel, busy, dialogRef, className, motion, heading }: {
  title: string; description?: string; children: ReactNode; cancel: () => void; busy?: boolean;
  dialogRef?: RefObject<HTMLDialogElement | null>;
  className?: string;
  motion?: "enter" | "exit";
  heading?: (titleId: string) => ReactNode;
}) {
  const id = useId();
  const ownRef = useRef<HTMLDialogElement>(null);
  const dialog = dialogRef ?? ownRef;
  useEffect(() => {
    const element = dialog.current;
    if (!element) return;
    const trigger = document.activeElement;
    element.showModal();
    element.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
    return () => {
      element.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, [dialog]);

  return (
    <dialog ref={dialog} className={className} data-motion={motion ?? "enter"} inert={motion === "exit"}
      aria-labelledby={`${id}-title`} aria-describedby={description ? `${id}-description` : undefined}
      onCancel={event => { event.preventDefault(); if (!busy) cancel(); }}>
      {heading ? heading(`${id}-title`) : <h2 id={`${id}-title`}>{title}</h2>}
      {description && <p id={`${id}-description`}>{description}</p>}
      {children}
    </dialog>
  );
}
