import { useLayoutEffect, useRef, type ComponentProps } from "react";

export function MovingChoices({ value, layoutKey, className, children, ref, ...group }: ComponentProps<"div"> & {
  value: string | number;
  layoutKey?: string | number;
}) {
  const container = useRef<HTMLDivElement>(null);
  const highlight = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const element = container.current;
    const pill = highlight.current;
    const selected = element?.querySelector<HTMLElement>(`[data-choice="${value}"]`);
    if (!element || !pill || !selected) return;
    let frame = 0;
    let disposed = false;
    const measure = () => {
      pill.style.transform = `translate3d(${selected.offsetLeft}px,${selected.offsetTop}px,0)`;
      pill.style.width = `${selected.offsetWidth}px`;
      pill.style.height = `${selected.offsetHeight}px`;
    };
    measure();
    if (pill.dataset.ready !== "true") {
      frame = requestAnimationFrame(() => {
        if (!disposed) pill.dataset.ready = "true";
      });
    }
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    observer.observe(selected);
    void document.fonts?.ready.then(() => { if (!disposed) measure(); });
    return () => {
      disposed = true;
      if (frame) cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [value, layoutKey]);
  return <div ref={ref} {...group}>
    <div ref={container} className={className}>
      <span className="choice-highlight" ref={highlight} aria-hidden />
      {children}
    </div>
  </div>;
}
