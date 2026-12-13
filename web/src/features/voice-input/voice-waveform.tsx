/*
 * The recording modal's waveform: the shapes of `wave.ts`, painted on a
 * canvas once per animation frame from the bars the microphone's samples
 * made (`levels.ts`). The painting reads the bars; it never touches the audio,
 * so capture and encoding never wait on it. Ink is the theme's `fg` while
 * recording and `faint` once stopped (it then stands still); the middle line
 * is `border-strong`. With less motion asked for, one level bar that fills
 * and empties in place stands in for it.
 */
import { useEffect, useRef, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { usePrefersReducedMotion } from "@/lib/reduced-motion";
import type { VoiceLevels } from "./levels";
import {
  BAR_WIDTH,
  eased,
  envelope,
  FADE,
  PULSE_BARS,
  PULSE_WIDTH,
  pulseTargets,
  pulseXs,
  ROUND_OFF,
  scrollingBars,
  type WaveStyle,
  waveStyle,
} from "./wave";

/** Space kept above and below the tallest bar. */
const MARGIN = 4;

/** A bar with round ends, added to the current path. */
function bar(ctx: CanvasRenderingContext2D, x: number, middle: number, width: number, height: number): void {
  const left = x - width / 2;
  const top = middle - height / 2;
  if (typeof ctx.roundRect === "function") ctx.roundRect(left, top, width, height, width / 2);
  else ctx.rect(left, top, width, height);
}

/** The left edge faded out, over whatever was painted. */
function fadeLeft(ctx: CanvasRenderingContext2D, height: number): void {
  const fade = ctx.createLinearGradient(0, 0, FADE, 0);
  fade.addColorStop(0, "rgba(0, 0, 0, 1)");
  fade.addColorStop(1, "rgba(0, 0, 0, 0)");
  ctx.globalCompositeOperation = "destination-out";
  ctx.fillStyle = fade;
  ctx.fillRect(0, 0, FADE, height);
  ctx.globalCompositeOperation = "source-over";
}

/** What a canvas keeps between frames: the pulse's heights as they ease, and how far the bars had scrolled. */
interface Painter {
  pulse: number[];
  pulseAt: number;
  age: number;
}

function paint(canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D, look: WaveStyle, levels: VoiceLevels, live: boolean, now: number, kept: Painter, start: number): void {
  const width = canvas.clientWidth;
  const height = canvas.clientHeight;
  if (!width || !height) return;
  const ratio = window.devicePixelRatio || 1;
  const pixelsWide = Math.round(width * ratio);
  const pixelsHigh = Math.round(height * ratio);
  if (canvas.width !== pixelsWide || canvas.height !== pixelsHigh) {
    canvas.width = pixelsWide;
    canvas.height = pixelsHigh;
  }
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  ctx.clearRect(0, 0, width, height);
  const css = getComputedStyle(canvas);
  const ink = css.getPropertyValue(live ? "--color-fg" : "--color-faint").trim() || css.color;
  const middle = height / 2;
  const room = height - 2 * MARGIN;
  const bars = levels.current();
  // Stopped, the bars stay where they were.
  if (live) kept.age = now - levels.newestAt();

  if (look === "pulse") {
    const targets = pulseTargets(bars.at(-1) ?? 0, (now - start) / 1000, room);
    const dt = now - kept.pulseAt;
    kept.pulseAt = now;
    if (live) for (let i = 0; i < PULSE_BARS; i++) kept.pulse[i] = eased(kept.pulse[i]!, targets[i]!, dt);
    ctx.fillStyle = ink;
    ctx.beginPath();
    pulseXs(width).forEach((x, i) => bar(ctx, x, middle, PULSE_WIDTH, kept.pulse[i]!));
    ctx.fill();
    return;
  }

  if (look === "envelope") {
    ctx.fillStyle = css.getPropertyValue("--color-border-strong").trim() || ink;
    ctx.fillRect(0, Math.round(middle) - 0.5, width, 1);
    const points = envelope(bars, kept.age, width, room);
    if (points.length > 1) {
      ctx.fillStyle = ink;
      ctx.beginPath();
      ctx.moveTo(points[0]!.x, middle);
      // Through the midpoints, each point a control point: a smooth outline over the levels.
      for (let i = 1; i < points.length; i++) {
        const point = points[i - 1]!;
        const next = points[i]!;
        ctx.quadraticCurveTo(point.x, middle - point.half, (point.x + next.x) / 2, middle - (point.half + next.half) / 2);
      }
      // Rounded off just after the newest point.
      const last = points[points.length - 1]!;
      ctx.lineTo(last.x, middle - last.half);
      const end = last.x + Math.min(last.half, ROUND_OFF);
      ctx.quadraticCurveTo(end, middle - last.half, end, middle);
      ctx.quadraticCurveTo(end, middle + last.half, last.x, middle + last.half);
      for (let i = points.length - 1; i > 0; i--) {
        const point = points[i]!;
        const next = points[i - 1]!;
        ctx.quadraticCurveTo(point.x, middle + point.half, (point.x + next.x) / 2, middle + (point.half + next.half) / 2);
      }
      ctx.closePath();
      ctx.fill();
    }
    fadeLeft(ctx, height);
    return;
  }

  ctx.fillStyle = ink;
  ctx.beginPath();
  for (const shape of scrollingBars(bars, kept.age, width, room)) bar(ctx, shape.x, middle, BAR_WIDTH, shape.height);
  ctx.fill();
  fadeLeft(ctx, height);
}

/** The canvas, painted every frame while recording and once more when it stops. */
function WaveCanvas({ levels, live, look }: { levels: VoiceLevels; live: boolean; look: WaveStyle }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const kept = useRef<Painter>({ pulse: Array.from({ length: PULSE_BARS }, () => PULSE_WIDTH), pulseAt: 0, age: 0 });
  const start = useRef(performance.now());
  useEffect(() => {
    const canvas = ref.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    let frame = 0;
    kept.current.pulseAt = performance.now();
    const draw = (now: number) => {
      paint(canvas, ctx, look, levels, live, now, kept.current, start.current);
      if (live) frame = requestAnimationFrame(draw);
    };
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, [levels, live, look]);
  return <canvas ref={ref} className="block size-full" />;
}

/**
 * The waveform while recording (and, standing still, while transcribing).
 * With less motion asked for, one level bar that fills and empties in place.
 */
export function VoiceWaveform({ levels, live }: { levels: VoiceLevels; live: boolean }) {
  const { t } = useTranslation();
  const bars = useSyncExternalStore(levels.subscribe, levels.current, levels.current);
  const still = usePrefersReducedMotion();
  if (still) {
    const level = Math.round((bars.at(-1) ?? 0) * 100);
    return (
      <div className="flex h-16 items-center">
        <div
          data-voice-meter=""
          role="meter"
          aria-label={t("input level")}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={level}
          className="h-2 w-full border border-border-strong"
        >
          <div className={cn("h-full", live ? "bg-fg" : "bg-faint")} style={{ width: `${level}%` }} />
        </div>
      </div>
    );
  }
  const look = waveStyle();
  return (
    <div data-voice-waveform="" data-wave={look} data-bars={bars.length} aria-hidden="true" className="h-16 w-full">
      <WaveCanvas levels={levels} live={live} look={look} />
    </div>
  );
}
