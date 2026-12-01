import { useEffect, useRef } from "react";

const cell = 5;
const connection_wave_duration = 640;

export function ConnectionWave({ progress, hue }: { progress: number; hue: number }) {
  const ref = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = ref.current;
    const context = canvas?.getContext("2d");
    if (!canvas || !context) return;
    const reduced = matchMedia("(prefers-reduced-motion: reduce)");
    const started = performance.now();
    let frame = 0;
    let width = 0;
    let height = 0;

    function paint(elapsed: number) {
      if (!context || !width || !height) return;
      context.clearRect(0, 0, width, height);
      const motion = reduced.matches ? 0 : Math.max(0, 1 - elapsed / connection_wave_duration);
      for (let y = 0, row = 0; y < height; y += cell, row++) {
        for (let x = 0, column = 0; x < width; x += cell, column++) {
          const distance = x / width - progress;
          const accent = Math.exp(-distance * distance * 11);
          const wave = 0.5 + 0.5 * Math.sin(x / 19 - row * 0.83 - motion * 5);
          const variation = ((column * 17 + row * 13) % 7) / 7;
          const alpha = 0.09 + accent * 0.18 + wave * (0.1 + 0.1 * motion) + variation * 0.05;
          context.fillStyle = `hsla(${hue}, 66%, ${37 + wave * 16}%, ${alpha})`;
          context.fillRect(x, y, cell - 1, cell - 1);
        }
      }
    }

    function resize() {
      if (!canvas || !context) return;
      const ratio = Math.min(devicePixelRatio, 2);
      width = canvas.clientWidth;
      height = canvas.clientHeight;
      canvas.width = Math.round(width * ratio);
      canvas.height = Math.round(height * ratio);
      context.setTransform(ratio, 0, 0, ratio, 0, 0);
      paint(performance.now() - started);
    }

    function tick(now: number) {
      const elapsed = now - started;
      paint(elapsed);
      if (!reduced.matches && elapsed < connection_wave_duration) {
        frame = requestAnimationFrame(tick);
      }
    }

    resize();
    if (!reduced.matches) frame = requestAnimationFrame(tick);
    const observer = new ResizeObserver(resize);
    observer.observe(canvas);
    const onMotionChange = () => {
      cancelAnimationFrame(frame);
      paint(connection_wave_duration);
    };
    reduced.addEventListener("change", onMotionChange);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      reduced.removeEventListener("change", onMotionChange);
    };
  }, [progress, hue]);

  return <canvas aria-hidden ref={ref} className="connection-wave" />;
}
