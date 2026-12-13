/*
 * What the recording modal's waveform draws: how loud the microphone is, one
 * bar per 50 ms, the newest last. Taken from the samples as they reach the
 * page, before they are resampled, in one pass over each piece: drawing it
 * costs the recording a sum of squares, and nothing waits for the drawing.
 * A bar is its 50 ms's RMS on a decibel scale, from the quiet floor
 * (−54 dBFS and below: 0) to loud speech (−6 dBFS and above: 1). Only these
 * numbers are kept, never the audio.
 */

/** The time one bar covers. */
export const LEVEL_BAR_MS = 50;
/** The bars kept: the last 3.2 s. */
export const LEVEL_BARS = 64;
/** The level drawn as nothing: quieter than a room. */
const FLOOR_DB = -54;
/** The level drawn full: speech close to the microphone, after the browser's gain control. */
const CEILING_DB = -6;

/** The level of an RMS amplitude: 0 at the floor and below, 1 at the ceiling and above. */
export function levelOf(rms: number): number {
  if (!(rms > 0)) return 0;
  const db = 20 * Math.log10(rms);
  return Math.min(1, Math.max(0, (db - FLOOR_DB) / (CEILING_DB - FLOOR_DB)));
}

/** The bars of a recording, as it is made; a store the waveform subscribes to. */
export class VoiceLevels {
  private bars: readonly number[] = [];
  private rate = 0;
  private sum = 0;
  private count = 0;
  private readonly listeners = new Set<() => void>();

  /** Samples (mono, at `rate`) as the microphone hands them over. */
  push(samples: Float32Array, rate: number): void {
    if (rate !== this.rate) {
      this.rate = rate;
      this.sum = 0;
      this.count = 0;
    }
    const per = Math.max(1, Math.round((rate * LEVEL_BAR_MS) / 1000));
    let added: number[] | null = null;
    for (let i = 0; i < samples.length; i++) {
      const sample = samples[i]!;
      // A sample that is not a number is silence, as the encoder takes it.
      if (Number.isFinite(sample)) this.sum += sample * sample;
      if (++this.count < per) continue;
      (added ??= []).push(levelOf(Math.sqrt(this.sum / per)));
      this.sum = 0;
      this.count = 0;
    }
    if (!added) return;
    const all = [...this.bars, ...added];
    this.bars = all.length > LEVEL_BARS ? all.slice(all.length - LEVEL_BARS) : all;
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
