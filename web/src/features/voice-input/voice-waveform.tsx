/*
 * The recording modal's waveform: the shapes of `wave.ts`, painted on a
 * canvas once per animation frame from the bars the microphone's samples
 * made (`levels.ts`). The painting reads the bars; it never touches the audio,
 * so capture and encoding never wait on it. Ink is the theme's `fg` while
 * recording and `faint` once stopped (it then stands still). With less
 * motion asked for, one level bar that fills and empties in place stands in
 * for it.
 */
import { useEffect, useRef, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { usePrefersReducedMotion } from "@/lib/reduced-motion";
import type { VoiceLevels } from "./levels";
import { BAR_WIDTH, FADE, scrollingBars } from "./wave";

/** Space kept above and below the tallest bar. */
const MARGIN = 4;

/** A bar with round ends, added to the current path. */
function bar(ctx: CanvasRenderingContext2D, x: number, middle: number, height: number): void {
  const left = x - BAR_WIDTH / 2;
  const top = middle - height / 2;
  if (typeof ctx.roundRect === "function") ctx.roundRect(left, top, BAR_WIDTH, height, BAR_WIDTH / 2);
  else ctx.rect(left, top, BAR_WIDTH, height);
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

/** One frame: the bars as they stand at `now`; `kept` is how far they had scrolled in the last frame painted while recording. */
function paint(canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D, levels: VoiceLevels, live: boolean, now: number, kept: { age: number }): void {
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
  ctx.fillStyle = css.getPropertyValue(live ? "--color-fg" : "--color-faint").trim() || css.color;
  // Stopped, the bars stay where they were.
  if (live) kept.age = now - levels.newestAt();
  const middle = height / 2;
  ctx.beginPath();
  for (const shape of scrollingBars(levels.current(), kept.age, width, height - 2 * MARGIN)) bar(ctx, shape.x, middle, shape.height);
  ctx.fill();
  fadeLeft(ctx, height);
}

/** The canvas, painted every frame while recording and once more when it stops. */
function WaveCanvas({ levels, live }: { levels: VoiceLevels; live: boolean }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const kept = useRef({ age: 0 });
  useEffect(() => {
    const canvas = ref.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    let frame = 0;
    const draw = (now: number) => {
      paint(canvas, ctx, levels, live, now, kept.current);
      if (live) frame = requestAnimationFrame(draw);
    };
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, [levels, live]);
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
  return (
    <div data-voice-waveform="" data-bars={bars.length} aria-hidden="true" className="h-16 w-full">
      <WaveCanvas levels={levels} live={live} />
    </div>
  );
}
