import { flushSync } from "react-dom";
import { prefersReducedMotion } from "./motion";

let transition: ViewTransition | undefined;
let sequence = 0;

export function animateAppearance(update: () => void) {
  const current = ++sequence;
  transition?.skipTransition();
  const apply = () => { if (current === sequence) flushSync(update); };
  if (prefersReducedMotion() || !document.startViewTransition) { apply(); return; }
  try {
    transition = document.startViewTransition(apply);
    void transition.ready.catch(() => undefined);
    void transition.finished.catch(() => undefined);
  } catch { apply(); }
}
