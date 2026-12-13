/*
 * The recording modal's waveform as shapes: what `voice-waveform.tsx` paints
 * on its canvas each animation frame, from the bars in `levels.ts`. Three
 * looks, one of which the modal draws (`waveStyle`):
 * - `bars`: thin bars with round ends, as tall above the middle line as
 *   below it, scrolling from right to left; silence is a dot;
 * - `envelope`: one smooth filled outline, mirrored about a thin middle
 *   line, scrolling from right to left;
 * - `pulse`: a row of round-ended bars about the centre that follow the
 *   level now, the middle ones tallest, each swaying a little on its own.
 * The scrolling looks move the bars on between two 50 ms bars, so the
 * waveform glides rather than steps, and fade out at the left.
 */
import { LEVEL_BAR_MS } from "./levels";

export type WaveStyle = "bars" | "envelope" | "pulse";

let style: WaveStyle = "bars";
/** The look the modal draws. */
export const waveStyle = (): WaveStyle => style;
/** Draw `next` from now on (the preview's `?wave=`, to compare the looks). */
export function pickWaveStyle(next: WaveStyle): void {
  style = next;
}

/** A scrolling bar's width, and the space between two. */
export const BAR_WIDTH = 3;
export const BAR_GAP = 3;
const PITCH = BAR_WIDTH + BAR_GAP;
/** The width at the left over which the scrolling looks fade out. */
export const FADE = 56;

/** A bar with round ends, centred on `x` and on the middle line. */
export interface WaveBar {
  x: number;
  height: number;
}

/** A bar's height: its level of the room it has, never less than its width (a dot). */
export function barHeight(level: number, room: number, width = BAR_WIDTH): number {
  return Math.max(width, Math.min(1, Math.max(0, level)) * room);
}

/** How far the bars have moved on since the newest came in, `age` ms ago: up to one bar's place, then they wait for the next. */
export function scrolled(age: number): number {
  return Math.min(1, Math.max(0, age / LEVEL_BAR_MS)) * PITCH;
}

/** The places of the bars, newest first: the newest at the right edge, each older one a bar's place further left, as far as `width` goes. */
function places(levels: readonly number[], age: number, width: number): { x: number; level: number }[] {
  const shift = scrolled(age);
  const out: { x: number; level: number }[] = [];
  for (let back = 0; back < levels.length; back++) {
    const x = width - BAR_WIDTH / 2 - back * PITCH - shift;
    if (x < -BAR_WIDTH) break;
    out.push({ x, level: levels[levels.length - 1 - back]! });
  }
  return out;
}

/** The `bars` look: one bar per level, `room` the tallest one can be. */
export function scrollingBars(levels: readonly number[], age: number, width: number, room: number): WaveBar[] {
  return places(levels, age, width).map(({ x, level }) => ({ x, height: barHeight(level, room) }));
}

/** The room the `envelope` look keeps at the right to round off its newest end. */
export const ROUND_OFF = 12;

/** A point on the `envelope` look's outline: `half` above the middle line (and as far below). */
export interface WavePoint {
  x: number;
  half: number;
}

/**
 * The `envelope` look's outline, left to right: a point per level, starting
 * on the middle line a bar's place before the oldest, never thinner than a
 * line. The newest point is `ROUND_OFF` short of the right edge, where the
 * outline rounds off.
 */
export function envelope(levels: readonly number[], age: number, width: number, room: number): WavePoint[] {
  const heard = places(levels, age, width - ROUND_OFF).reverse();
  if (heard.length === 0) return [];
  const half = (level: number) => Math.max(0.75, (Math.min(1, Math.max(0, level)) * room) / 2);
  const points = heard.map(({ x, level }) => ({ x, half: half(level) }));
  return [{ x: heard[0]!.x - PITCH, half: 0 }, ...points];
}

/** The `pulse` look: its bars, their width, and the space between two. */
export const PULSE_BARS = 25;
export const PULSE_WIDTH = 4;
export const PULSE_GAP = 6;

/** Where the pulse's bars stand: centred in `width`. */
export function pulseXs(width: number): number[] {
  const span = PULSE_BARS * PULSE_WIDTH + (PULSE_BARS - 1) * PULSE_GAP;
  const left = (width - span) / 2 + PULSE_WIDTH / 2;
  return Array.from({ length: PULSE_BARS }, (_, i) => left + i * (PULSE_WIDTH + PULSE_GAP));
}

/**
 * The heights the pulse's bars head for at `level`, `seconds` into the
 * recording: highest in the middle, falling away to a third at the ends,
 * mirrored about the centre, each swaying slowly by up to a fifth on its own.
 */
export function pulseTargets(level: number, seconds: number, room: number): number[] {
  const mid = (PULSE_BARS - 1) / 2;
  return Array.from({ length: PULSE_BARS }, (_, i) => {
    const from = Math.abs(i - mid);
    const shape = 0.32 + 0.68 * Math.cos(((from / mid) * Math.PI) / 2) ** 2;
    const sway = 0.82 + 0.18 * Math.sin(seconds * (2.1 + 0.37 * from) + from * 1.3);
    return barHeight(level * shape * sway, room, PULSE_WIDTH);
  });
}

/** A pulse bar's height `dt` ms on, easing towards `target`: up in about 70 ms, down in about 160 ms. */
export function eased(height: number, target: number, dt: number): number {
  const ease = target > height ? 70 : 160;
  return target + (height - target) * Math.exp(-Math.max(0, dt) / ease);
}
