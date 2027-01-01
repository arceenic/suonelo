"use client";

import dynamic from "next/dynamic";
import { memo, useLayoutEffect, useRef, useState } from "react";

const DarkVeil = dynamic(() => import("./dark-veil").then(m => m.DarkVeil), { ssr: false });

type Surface = { color: string; lightMode: boolean; reducedMotion: boolean; dpr: number };

export const VeilBackground = memo(function VeilBackground() {
  const layer = useRef<HTMLDivElement>(null);
  const [surface, setSurface] = useState<Surface>();
  const [contextVersion, setContextVersion] = useState(0);

  useLayoutEffect(() => {
    const element = layer.current;
    if (!element) return;
    const app = element.closest<HTMLElement>("#app") ?? document.getElementById("app");
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => {
      const next: Surface = {
        color: getComputedStyle(element).color,
        lightMode: app?.dataset.mode !== "dark",
        reducedMotion: motion.matches,
        dpr: Math.min(0.64, 900 / Math.max(1, element.clientWidth), 640 / Math.max(1, element.clientHeight)),
      };
      setSurface(cur => cur && (Object.keys(next) as (keyof Surface)[]).every(k => cur[k] === next[k]) ? cur : next);
    };
    const updateVisibility = () => element.toggleAttribute("data-hidden", document.hidden);
    const contextLost = (e: Event) => { e.preventDefault(); element.querySelector("[data-rendered]")?.removeAttribute("data-rendered"); };
    const contextRestored = () => setContextVersion(v => v + 1);
    const resize = new ResizeObserver(update);
    const theme = new MutationObserver(update);
    resize.observe(element);
    if (app) theme.observe(app, { attributes: true, attributeFilter: ["data-theme", "data-mode"] });
    motion.addEventListener("change", update);
    document.addEventListener("visibilitychange", updateVisibility);
    element.addEventListener("webglcontextlost", contextLost, true);
    element.addEventListener("webglcontextrestored", contextRestored, true);
    update();
    updateVisibility();
    return () => {
      resize.disconnect();
      theme.disconnect();
      motion.removeEventListener("change", update);
      document.removeEventListener("visibilitychange", updateVisibility);
      element.removeEventListener("webglcontextlost", contextLost, true);
      element.removeEventListener("webglcontextrestored", contextRestored, true);
    };
  }, []);

  return (
    <div className="player-veil" ref={layer} aria-hidden="true">
      {surface && (
        <DarkVeil
          key={`${contextVersion}-${surface.reducedMotion}`}
          color={surface.color} lightMode={surface.lightMode} dpr={surface.dpr}
          paused={surface.reducedMotion} speed={0.42} scale={surface.lightMode ? 1.09 : 1.42}
          flow={1.55} rotation={12} variation={4} brightness={surface.lightMode ? 1.24 : 1}
          sheen={0.37} glow={0.39} warp={0.18} grain={0.008} quality={0.72}
          fade={surface.lightMode ? 0.22 : 0.32} opacity={surface.lightMode ? 0.73 : 0.79}
        />
      )}
    </div>
  );
});
