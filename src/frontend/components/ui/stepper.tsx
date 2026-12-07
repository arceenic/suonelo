import { Check } from "lucide-react";
import {
  Children, isValidElement, useEffect, useLayoutEffect, useRef, useState,
  type CSSProperties, type HTMLAttributes, type ReactElement, type ReactNode,
} from "react";

const useIsomorphicLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;
const STEPPER_THEME_DEFAULTS = {
  "--stepper-tile": "linear-gradient(180deg, #3a3644 0%, #27242f 100%)",
  "--stepper-tile-edge": "rgba(255, 255, 255, 0.07)",
  "--stepper-tile-highlight": "rgba(255, 255, 255, 0.12)",
  "--stepper-tile-shadow": "0 4px 10px -4px rgba(0, 0, 0, 0.7)",
  "--stepper-well": "rgba(255, 255, 255, 0.07)",
  "--stepper-ink": "#f4f4f5",
  "--stepper-muted": "rgba(244, 244, 245, 0.55)",
  "--stepper-faint": "rgba(244, 244, 245, 0.22)",
  "--stepper-solid": "#f4f4f5",
  "--stepper-solid-ink": "#18181b",
  "--stepper-hover-fill": "rgba(255, 255, 255, 0.04)",
} as CSSProperties;

const SPRING = "linear(0, 0.0603, 0.2033, 0.3821, 0.5633, 0.7258, 0.8584, 0.9574, 1.0242, 1.0634, 1.0809, 1.0828, 1.0747, 1.0613, 1.046, 1.0313, 1.0186, 1.0085, 1.0012, 0.9965, 0.994, 0.9931, 0.9933, 0.9941, 0.9953, 0.9966, 0.9978, 0.9988, 1)";
const SETTLE = "cubic-bezier(0.22, 1, 0.36, 1)";
const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));
const formatSize = (value: number | string) => (typeof value === "number" ? `${value}px` : value);
const ease = () => typeof CSS !== "undefined" && CSS.supports?.("transition-timing-function", "linear(0, 1)")
  ? SPRING : "cubic-bezier(0.34, 1.4, 0.64, 1)";

function StepperCheck() {
  const ref = useRef<HTMLSpanElement>(null);
  useIsomorphicLayoutEffect(() => {
    const path = ref.current?.querySelector("path");
    if (!path || typeof path.animate !== "function") return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    path.style.strokeDasharray = "24";
    path.animate([{ strokeDashoffset: 24 }, { strokeDashoffset: 0 }], { duration: 360, easing: SETTLE });
  }, []);
  return <span ref={ref} className="stepper__check"><Check size={16} strokeWidth={2.4} aria-hidden /></span>;
}

interface StepProps { title?: string; children: ReactNode; }
export function Step({ children }: StepProps) { return <div className="stepper__step">{children}</div>; }

interface StepperProps extends Omit<HTMLAttributes<HTMLDivElement>, "children"> {
  children: ReactNode; step: number; onStepChange?: (step: number) => void;
  linear?: boolean; disableStepIndicators?: boolean; radius?: number; width?: number | string;
}

export function Stepper({
  children, step, onStepChange = () => {}, linear = false, disableStepIndicators = false,
  radius = 24, width = 440, className = "", style, ...rest
}: StepperProps) {
  const steps = Children.toArray(children).filter((child): child is ReactElement<StepProps> =>
    isValidElement<StepProps>(child));
  const total = steps.length;
  const current = clamp(Math.round(step), 1, total);
  const labelled = steps.some(entry => Boolean(entry.props.title));
  const [tight, setTight] = useState(false);
  const [reached, setReached] = useState(current);
  if (current > reached) setReached(current);
  const [view, setView] = useState<{ step: number; previous: number | null; direction: number; id: number }>({
    step: current, previous: null, direction: 1, id: 0,
  });
  if (view.step !== current) {
    setView({ step: current, previous: view.step, direction: current > view.step ? 1 : -1, id: view.id + 1 });
  }

  const rootRef = useRef<HTMLDivElement>(null);
  const trackRef = useRef<HTMLDivElement>(null);
  const gliderRef = useRef<HTMLSpanElement>(null);
  const markerRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const titleRefs = useRef<(HTMLSpanElement | null)[]>([]);
  const viewportRef = useRef<HTMLDivElement>(null);
  const paneRef = useRef<HTMLDivElement>(null);
  const leavingRef = useRef<HTMLDivElement>(null);
  const heightRef = useRef(0);
  const labelWidths = useRef<number[]>([]);
  const tightRef = useRef(false);
  tightRef.current = tight;
  const placedRef = useRef(false);

  const go = (target: number) => {
    const next = clamp(target, 1, total);
    if (next !== current) onStepChange(next);
  };
  const reachable = (number: number) =>
    !disableStepIndicators && number !== current && (!linear || number <= Math.min(reached, total));

  useIsomorphicLayoutEffect(() => {
    const root = rootRef.current;
    if (!root) return;
    const measure = () => {
      const track = trackRef.current;
      if (!track || !labelled) { setTight(false); return; }
      const segments = markerRefs.current.slice(0, total);
      if (!tightRef.current) {
        segments.forEach((segment, index) => {
          const title = titleRefs.current[index];
          labelWidths.current[index] = title && segment?.contains(title) ? title.scrollWidth + 8 : 0;
        });
      }
      const badges = segments.reduce((sum, seg) => sum + (seg?.firstElementChild?.getBoundingClientRect().width ?? 22) + 20, 0);
      const labels = labelWidths.current.slice(0, total).reduce((sum, value) => sum + (value || 0), 0);
      const room = track.clientWidth - 8 - 4 * Math.max(0, total - 1);
      setTight(badges + labels > room + 0.5);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(root);
    return () => observer.disconnect();
  }, [labelled, total]);

  useIsomorphicLayoutEffect(() => {
    const viewport = viewportRef.current;
    if (!viewport) return;
    heightRef.current = viewport.offsetHeight;
    const observer = new ResizeObserver(() => { heightRef.current = viewport.offsetHeight; });
    observer.observe(viewport);
    return () => observer.disconnect();
  }, []);

  useIsomorphicLayoutEffect(() => {
    if (view.id === 0) return;
    const viewport = viewportRef.current, pane = paneRef.current, leaving = leavingRef.current, id = view.id;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const finish = () => setView(state => (state.id === id ? { ...state, previous: null } : state));
    if (leaving && pane && leaving.contains(document.activeElement)) pane.focus({ preventScroll: true });
    if (!viewport || typeof viewport.animate !== "function") { finish(); return; }
    for (const element of [viewport, pane, leaving]) element?.getAnimations().forEach(a => a.cancel());
    const from = heightRef.current, to = viewport.offsetHeight, spring = ease();
    if (Math.abs(from - to) > 0.5) {
      viewport.animate([{ height: `${from}px` }, { height: `${to}px` }], { duration: reduced ? 200 : 560, easing: reduced ? SETTLE : spring });
    }
    const shift = reduced ? 0 : 36;
    if (pane) {
      if (shift) pane.animate([{ transform: `translateX(${view.direction * shift}px)` }, { transform: "none" }], { duration: 560, easing: spring });
      pane.animate([{ opacity: 0 }, { opacity: 0, offset: 0.25 }, { opacity: 1 }], { duration: 420, easing: "ease-out" });
    }
    if (leaving) {
      leaving.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 140, easing: "cubic-bezier(0.2, 0, 0.4, 1)", fill: "forwards" });
      const exit = leaving.animate([{ transform: "none" }, { transform: `translateX(${-view.direction * shift}px)` }],
        { duration: 200, easing: "cubic-bezier(0.4, 0, 1, 1)", fill: "forwards" });
      exit.onfinish = finish;
    } else finish();
  }, [view.id]);

  useIsomorphicLayoutEffect(() => {
    const track = trackRef.current, glider = gliderRef.current;
    if (!track || !glider) return;
    const place = (animate: boolean) => {
      const segment = markerRefs.current[Math.min(current, total) - 1];
      if (!segment) return;
      const spring = ease();
      glider.style.transition = animate
        ? `transform 560ms ${spring}, width 560ms ${spring}, height 560ms ${spring}, opacity 200ms ease` : "opacity 200ms ease";
      glider.style.transform = `translate3d(${segment.offsetLeft}px, ${segment.offsetTop}px, 0)`;
      glider.style.width = `${segment.offsetWidth}px`;
      glider.style.height = `${segment.offsetHeight}px`;
      glider.style.opacity = "1";
    };
    place(placedRef.current && !window.matchMedia("(prefers-reduced-motion: reduce)").matches);
    placedRef.current = true;
    const observer = new ResizeObserver(() => place(false));
    observer.observe(track);
    return () => observer.disconnect();
  }, [current, total, labelled, tight]);

  return (
    <div {...rest} ref={rootRef} className={`stepper stepper--horizontal ${className}`.trim()}
      style={{ ...STEPPER_THEME_DEFAULTS, "--stepper-radius": `${Math.max(0, radius)}px`, "--stepper-width": formatSize(width), ...style } as CSSProperties}>
      <div className="stepper__header">
        <div ref={trackRef} className="stepper__track">
          <span ref={gliderRef} className="stepper__glider" aria-hidden />
          {steps.map((entry, index) => {
            const number = index + 1;
            const status = number < current ? "complete" : number === current ? "active" : "upcoming";
            const title = entry.props.title;
            return (
              <button key={number} ref={element => { markerRefs.current[index] = element; }} type="button"
                className="stepper__segment" data-status={status}
                aria-label={typeof title === "string" ? `Step ${number}: ${title}` : `Step ${number}`}
                aria-current={number === current ? "step" : undefined} disabled={!reachable(number)} onClick={() => go(number)}>
                <span className="stepper__badge" data-status={status}>{status === "complete" ? <StepperCheck /> : number}</span>
                {title && !tight && (
                  <span className="stepper__text">
                    <span ref={element => { titleRefs.current[index] = element; }} className="stepper__title" data-status={status}>{title}</span>
                  </span>
                )}
              </button>
            );
          })}
        </div>
      </div>
      <div className="stepper__body">
        <div ref={viewportRef} className="stepper__viewport" aria-live="polite">
          {view.previous !== null && (
            <div key={view.id - 1} ref={leavingRef} className="stepper__pane stepper__pane--leaving" aria-hidden inert>
              {steps[view.previous - 1]}
            </div>
          )}
          <div key={view.id} ref={paneRef} className="stepper__pane" tabIndex={-1}>{steps[view.step - 1]}</div>
        </div>
      </div>
    </div>
  );
}
