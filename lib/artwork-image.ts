import { observeActivity } from "./application-activity";

/** Retry only a requested image, with a finite backoff and no hidden-window work. */
export function loadArtworkImage(url: string, loaded: (url: string) => void, failed: () => void) {
  let disposed = false, attempt = 0, timer: ReturnType<typeof setTimeout> | undefined, image: HTMLImageElement | undefined;
  const delays = [120, 400, 1200];
  let active = false, stopActivity: (() => void) | undefined;
  const load = () => {
    if (disposed || !active) return;
    const candidate = new Image(); image = candidate; candidate.decoding = "async";
    candidate.onload = () => { if (!disposed && active && image === candidate) { cleanup(); loaded(url); } };
    candidate.onerror = () => {
      if (disposed || !active || image !== candidate) return;
      image = undefined; candidate.onload = null; candidate.onerror = null;
      if (attempt >= delays.length) { cleanup(); failed(); return; }
      const delay = delays[attempt++];
      timer = setTimeout(() => { timer = undefined; load(); }, delay);
    };
    candidate.src = url;
  };
  const park = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    if (image) { image.onload = null; image.onerror = null; image.src = ""; image = undefined; }
  };
  const cleanup = () => {
    disposed = true;
    stopActivity?.();
    if (timer !== undefined) clearTimeout(timer);
    if (image) { image.onload = null; image.onerror = null; image.src = ""; }
  };
  stopActivity = observeActivity(value => {
    if (disposed || active === value.active) return;
    active = value.active;
    if (active) load(); else park();
  });
  if (disposed) stopActivity();
  return cleanup;
}
