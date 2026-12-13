/*
 * What the recording modal's waveform draws: how loud the microphone is, one
 * bar per 50 ms, the newest last. Taken from the samples as they reach the
 * page, before they are resampled, in one pass over each piece: drawing it
 * costs the recording a sum of squares, and nothing waits for the drawing.
 *
 * A bar is its 50 ms's RMS on a decibel scale, from the quiet floor
 * (−60 dBFS and below: 0) to loud speech (−12 dBFS and above: 1), bent so
 * that quiet and loud speech stand apart (`levelOf`). The bars drawn are
 * smoothed as a level meter is: they rise at once and fall away slowly
 * (`smoothed`), so a word reads as one shape rather than as a comb. Only
 * these numbers are kept, never the audio.
 */

/** The time one bar covers. */
export const LEVEL_BAR_MS = 50;
/** The bars kept: the last 4 s, more than the widest waveform shows. */
export const LEVEL_BARS = 80;
/** The level drawn as nothing: quieter than a room. */
const FLOOR_DB = -60;
/** The level drawn full: speech close to the microphone, after the browser's gain control. */
const CEILING_DB = -12;
/** How much the scale bends: above 1, quiet speech is drawn lower than loud speech by more than the decibels alone say. */
const CURVE = 2;
/** How far a bar goes towards a louder level at once. */
const ATTACK = 0.8;
/** How far a bar goes towards a quieter level at once: the rest it falls over the next bars. */
const RELEASE = 0.35;

/** The level of an RMS amplitude: 0 at the floor and below, 1 at the ceiling and above. */
export function levelOf(rms: number): number {
  if (!(rms > 0)) return 0;
  const db = 20 * Math.log10(rms);
  const linear = Math.min(1, Math.max(0, (db - FLOOR_DB) / (CEILING_DB - FLOOR_DB)));
  return linear ** CURVE;
}

/** The bar drawn after `previous` for a level heard of `heard`: up at once, down slowly. */
export function smoothed(previous: number, heard: number): number {
  return previous + (heard - previous) * (heard > previous ? ATTACK : RELEASE);
}

/** The bars of a recording, as it is made; a store the waveform subscribes to. */
export class VoiceLevels {
  private bars: readonly number[] = [];
  private newest = 0;
  private rate = 0;
  private sum = 0;
  private count = 0;
  private readonly listeners = new Set<() => void>();

  /** `now` dates the bars, so that the waveform can scroll between them. */
  constructor(private readonly now: () => number = () => performance.now()) {}

  /** Samples (mono, at `rate`) as the microphone hands them over. */
  push(samples: Float32Array, rate: number): void {
    if (rate !== this.rate) {
      this.rate = rate;
      this.sum = 0;
      this.count = 0;
    }
    const per = Math.max(1, Math.round((rate * LEVEL_BAR_MS) / 1000));
    let added: number[] | null = null;
    let last = this.bars.at(-1) ?? 0;
    for (let i = 0; i < samples.length; i++) {
      const sample = samples[i]!;
      // A sample that is not a number is silence, as the encoder takes it.
      if (Number.isFinite(sample)) this.sum += sample * sample;
      if (++this.count < per) continue;
      last = smoothed(last, levelOf(Math.sqrt(this.sum / per)));
      (added ??= []).push(last);
      this.sum = 0;
      this.count = 0;
    }
    if (!added) return;
    const all = [...this.bars, ...added];
    this.bars = all.length > LEVEL_BARS ? all.slice(all.length - LEVEL_BARS) : all;
    this.newest = this.now();
    this.emit();
  }

  /** None: a recording starts. */
  reset(): void {
    this.sum = 0;
    this.count = 0;
    if (this.bars.length === 0) return;
    this.bars = [];
    this.emit();
  }

  /** The bars so far, oldest first; the same array until a bar is added. */
  readonly current = (): readonly number[] => this.bars;

  /** When the newest bar came in (on `now`'s clock). */
  readonly newestAt = (): number => this.newest;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private emit(): void {
    for (const listener of this.listeners) listener();
  }
}
