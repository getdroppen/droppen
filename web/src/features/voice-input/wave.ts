/*
 * The recording modal's waveform as shapes: what `voice-waveform.tsx` paints
 * on its canvas each animation frame, from the bars in `levels.ts`. Thin bars
 * with round ends, as tall above the middle line as below it, scrolling from
 * right to left; silence is a dot. The bars move on between two 50 ms bars,
 * so the waveform glides rather than steps, and fade out at the left.
 */
import { LEVEL_BAR_MS } from "./levels";

/** A bar's width, and the space between two. */
export const BAR_WIDTH = 3;
export const BAR_GAP = 3;
const PITCH = BAR_WIDTH + BAR_GAP;
/** The width at the left over which the bars fade out. */
export const FADE = 56;

/** A bar with round ends, centred on `x` and on the middle line. */
export interface WaveBar {
  x: number;
  height: number;
}

/** A bar's height: its level of the room it has, never less than its width (a dot). */
export function barHeight(level: number, room: number): number {
  return Math.max(BAR_WIDTH, Math.min(1, Math.max(0, level)) * room);
}

/** How far the bars have moved on since the newest came in, `age` ms ago: up to one bar's place, then they wait for the next. */
export function scrolled(age: number): number {
  return Math.min(1, Math.max(0, age / LEVEL_BAR_MS)) * PITCH;
}

/**
 * The bars, newest first, one per level: the newest at the right edge, each
 * older one a bar's place further left, as far as `width` goes; `room` the
 * tallest one can be.
 */
export function scrollingBars(levels: readonly number[], age: number, width: number, room: number): WaveBar[] {
  const shift = scrolled(age);
  const out: WaveBar[] = [];
  for (let back = 0; back < levels.length; back++) {
    const x = width - BAR_WIDTH / 2 - back * PITCH - shift;
    if (x < -BAR_WIDTH) break;
    out.push({ x, height: barHeight(levels[levels.length - 1 - back]!, room) });
  }
  return out;
}
