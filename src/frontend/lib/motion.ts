export const dialogExitMs = 160;
export const motionOut = "cubic-bezier(.23,1,.32,1)";

export function prepareDialogExit(dialog: HTMLDialogElement | null) {
  if (!dialog) return;
  const frame = getComputedStyle(dialog);
  dialog.style.setProperty("--dialog-exit-transform", frame.transform);
  dialog.style.setProperty("--dialog-exit-opacity", frame.opacity);
  dialog.style.setProperty("--dialog-exit-shade", getComputedStyle(dialog, "::backdrop").opacity);
}
