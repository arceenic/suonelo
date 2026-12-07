import { useEffect, useRef, type RefObject } from "react";
import { motionOut } from "@/lib/motion";

export function usePopupStagger(list: RefObject<HTMLElement | null>, selector: string, open: boolean) {
  const lastClose = useRef(-Infinity);
  const played = useRef(false);
  useEffect(() => {
    if (!open) {
      lastClose.current = performance.now();
      return;
    }
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    if (played.current && performance.now() - lastClose.current < 220) return;
    const frame = requestAnimationFrame(() => {
      const element = list.current;
      if (!element) return;
      played.current = true;
      const bounds = element.getBoundingClientRect();
      [...element.querySelectorAll(selector)].filter(row => {
        const { top, bottom } = row.getBoundingClientRect();
        return top < bounds.bottom && bottom > bounds.top;
      }).slice(0, 6).forEach((row, index) => row.animate([
        { opacity: 0.55, translate: "3px 0" },
        { opacity: 1, translate: "none" },
      ], { duration: 135, delay: index * 8, easing: motionOut, fill: "backwards" }));
    });
    return () => cancelAnimationFrame(frame);
  }, [list, selector, open]);
}
