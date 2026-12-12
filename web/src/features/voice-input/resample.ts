/*
 * The microphone's samples, at whatever rate the page's audio runs (44.1 or
 * 48 kHz, as a rule), brought to the 16 kHz a recording is sent at, as they
 * arrive. Each output sample is a windowed-sinc interpolation of the input
 * around its time: band-limited below the lower of the two Nyquist rates, so
 * a tone the 16 kHz recording cannot hold is filtered out rather than folded
 * back into speech. Fed in pieces, it gives exactly what it gives fed all at
 * once.
 */
import { VOICE_SAMPLE_RATE } from "./wav";

/** Zero crossings of the sinc on each side: the filter's length, in output samples. */
const ZERO_CROSSINGS = 16;
/** How far below the lower Nyquist rate the cut-off lies, to leave the window room to roll off. */
const ROLL_OFF = 0.92;
/** Points of the filter tabulated per input sample; between them it is interpolated. */
const TABLE_STEPS = 512;

export class Resampler {
  /** Input samples per output sample. */
  private readonly step: number;
  /** The cut-off, in cycles per input sample. */
  private readonly cutoff: number;
  /** The filter's half-width, in input samples. */
  private readonly half: number;
  /** The filter from 0 to `half` input samples out, `TABLE_STEPS` points a sample. */
  private readonly table: Float64Array;
  /** The input not yet behind every output still to come. */
  private pending = new Float32Array(0);
  /** The absolute index of `pending[0]` in the whole input. */
  private offset = 0;
  /** Input samples taken so far. */
  private taken = 0;
  /** Output samples given so far. */
  private given = 0;

  constructor(
    readonly from: number,
    readonly to: number = VOICE_SAMPLE_RATE,
  ) {
    if (!(from > 0 && to > 0)) throw new RangeError(`cannot resample ${from} Hz to ${to} Hz`);
    this.step = from / to;
    this.cutoff = (0.5 * Math.min(1, to / from)) * ROLL_OFF;
    this.half = ZERO_CROSSINGS / (2 * this.cutoff);
    const points = Math.ceil(this.half * TABLE_STEPS) + 2;
    this.table = new Float64Array(points);
    for (let i = 0; i < points; i++) this.table[i] = this.kernel(i / TABLE_STEPS);
  }

  /** Input samples held for outputs still to come. */
  get buffered(): number {
    return this.pending.length;
  }

  /** Take `input`; the output samples it completes. */
  push(input: Float32Array): Float32Array {
    if (this.from === this.to) return input.slice();
    const joined = new Float32Array(this.pending.length + input.length);
    joined.set(this.pending);
    joined.set(input, this.pending.length);
    this.pending = joined;
    this.taken += input.length;
    return this.drain(false);
  }

  /** The output samples still owed once the input has ended (silence after it). */
  flush(): Float32Array {
    if (this.from === this.to) return new Float32Array(0);
    return this.drain(true);
  }

  private drain(ended: boolean): Float32Array {
    const out: number[] = [];
    for (;;) {
      const center = this.given * this.step;
      // An output sample needs the input up to its window's end; at the end
      // of the input, every one whose time lies within it is owed.
      if (ended ? center >= this.taken : Math.floor(center + this.half) >= this.taken) break;
      out.push(this.at(center));
      this.given++;
    }
    const keep = Math.max(this.offset, Math.floor(this.given * this.step - this.half));
    if (keep > this.offset) {
      this.pending = this.pending.slice(keep - this.offset);
      this.offset = keep;
    }
    return Float32Array.from(out);
  }

  /** The output at input time `center`: the window's weighted sum, the weights summing to one. */
  private at(center: number): number {
    let sum = 0;
    let weights = 0;
    const last = Math.floor(center + this.half);
    for (let k = Math.ceil(center - this.half); k <= last; k++) {
      const w = this.weight(center - k);
      weights += w;
      const i = k - this.offset;
      // Before the input began, and after it ended, is silence.
      if (i >= 0 && i < this.pending.length) sum += w * (this.pending[i] ?? 0);
    }
    return weights === 0 ? 0 : sum / weights;
  }

  /** The filter at `x` input samples from an output sample's time, read off the table. */
  private weight(x: number): number {
    const at = Math.abs(x) * TABLE_STEPS;
    const i = Math.floor(at);
    const below = this.table[i] ?? 0;
    const above = this.table[i + 1] ?? 0;
    return below + (above - below) * (at - i);
  }

  /** The filter itself: a sinc under a Blackman window, nothing past `half`. */
  private kernel(x: number): number {
    const t = x / this.half;
    if (t >= 1) return 0;
    const a = Math.PI * 2 * this.cutoff * x;
    const sinc = a === 0 ? 1 : Math.sin(a) / a;
    return sinc * (0.42 + 0.5 * Math.cos(Math.PI * t) + 0.08 * Math.cos(2 * Math.PI * t));
  }
}
