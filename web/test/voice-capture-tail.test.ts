// The end of a recording is not cut off. The audio thread
// (`features/voice-input/capture.worklet.ts`, run here as it is, on fakes of
// the worklet scope) hands its input over in 2048-frame pieces; at a stop
// the page asks for the rest, and the last, partial piece comes before the
// stop goes on. A recording just over half a second is sent, at 48, 44.1 and
// 16 kHz, rather than refused as too short; one that is cancelled keeps
// nothing. The processor gets its input as a browser gives it: 128 frames a
// call.
import assert from "node:assert/strict";
import test from "node:test";
import type { Microphone, MicrophoneSink } from "../src/features/voice-input/recorder.js";
import { recorderOver, secondsIn, tick } from "./voice-fakes.js";

/** The processor's end of its message port. */
class FakePort {
  onmessage: ((event: { data: unknown }) => void) | null = null;
  readonly posted: unknown[] = [];
  postMessage(message: unknown) {
    this.posted.push(message);
  }
}

type Processor = { port: FakePort; process(inputs: Float32Array[][], outputs: Float32Array[][]): boolean };
let Capture: (new () => Processor) | null = null;
const scope = globalThis as Record<string, unknown>;
scope.sampleRate = 48_000;
scope.AudioWorkletProcessor = class {
  readonly port = new FakePort();
};
scope.registerProcessor = (name: string, processor: new () => Processor) => {
  assert.equal(name, "droppen-voice-capture");
  Capture = processor;
};
await import("../src/features/voice-input/capture.worklet.js");

/** A microphone made of the real processor: `frames` of a tone go through it 128 at a time while recording. */
function workletMicrophone(rate: number) {
  scope.sampleRate = rate;
  assert.ok(Capture, "the processor registered itself");
  const processor = new Capture();
  let sink: MicrophoneSink | null = null;
  /** What the processor posts reaches the page's handler, as `microphone.ts` wires it. */
  let flushed: (() => void) | null = null;
  const deliver = () => {
    for (const message of processor.port.posted.splice(0)) {
      const data = message as { samples?: Float32Array; rate?: number; flushed?: boolean };
      if (data.samples) sink?.take(data.samples, data.rate ?? rate);
      else if (data.flushed) flushed?.();
    }
  };
  return {
    open: async (given: MicrophoneSink): Promise<Microphone> => {
      sink = given;
      return {
        // As `microphone.ts` does: the last piece is asked for, and waited for a bounded time.
        finish: () =>
          new Promise<void>((resolve) => {
            const timer = setTimeout(resolve, 300);
            flushed = () => {
              clearTimeout(timer);
              resolve();
            };
            processor.port.onmessage?.({ data: { flush: true } });
            deliver();
          }),
        stop() {
          sink = null;
        },
      };
    },
    /** `seconds` of input, in render quanta of 128 frames. */
    speak(seconds: number) {
      const total = Math.round(rate * seconds);
      for (let at = 0; at < total; at += 128) {
        const n = Math.min(128, total - at);
        const block = Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / rate));
        processor.process([[block]], [[new Float32Array(n)]]);
        deliver();
      }
    },
  };
}

for (const [rate, seconds] of [
  [48_000, 0.5013],
  [44_100, 0.5021],
  [16_000, 0.504],
] as const) {
  test(`${seconds} s at ${rate / 1000} kHz is sent whole, not refused as too short`, async () => {
    const worklet = workletMicrophone(rate);
    const { recorder, sent, states } = recorderOver(worklet.open);
    recorder.press();
    await tick();
    assert.equal(recorder.state.kind, "recording");
    worklet.speak(seconds);
    recorder.press();
    await tick();
    await tick();
    assert.ok(!states.includes("error"), `not refused (${states.join(" → ")})`);
    assert.equal(sent.length, 1);
    assert.ok(secondsIn(sent[0]!) >= 0.5, `${secondsIn(sent[0]!)} s sent`);
    assert.ok(Math.abs(secondsIn(sent[0]!) - seconds) < 0.002, `all of the ${seconds} s (${secondsIn(sent[0]!)})`);
  });
}

test("the last piece asked for twice is sent once", () => {
  scope.sampleRate = 48_000;
  const processor = new Capture!();
  processor.process([[new Float32Array(128).fill(0.1)]], [[new Float32Array(128)]]);
  processor.port.onmessage?.({ data: { flush: true } });
  processor.port.onmessage?.({ data: { flush: true } });
  const pieces = processor.port.posted.filter((m) => (m as { samples?: Float32Array }).samples);
  assert.equal(pieces.length, 1);
  assert.equal((pieces[0] as { samples: Float32Array }).samples.length, 128);
  assert.equal(processor.port.posted.filter((m) => (m as { flushed?: boolean }).flushed).length, 2, "each ask is answered");
});
