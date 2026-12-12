// Fakes for the recorder's own tests (`features/voice-input/recorder.ts`): a
// clock that moves only when told, and a microphone that opens, finishes and
// fails when told and keeps what it was asked.
import type { Microphone, MicrophoneSink, OpenMicrophone, Transcribe, VoiceClock, VoiceState } from "../src/features/voice-input/recorder.js";
import { VoiceRecorder } from "../src/features/voice-input/recorder.js";

export function fakeClock() {
  let now = 1_000;
  let timers: { at: number; run: () => void; id: number }[] = [];
  let next = 0;
  const clock: VoiceClock = {
    now: () => now,
    setTimeout: (run, ms) => {
      const id = ++next;
      timers.push({ at: now + ms, run, id });
      return id;
    },
    clearTimeout: (id) => {
      timers = timers.filter((t) => t.id !== id);
    },
  };
  return {
    clock,
    pending: () => timers.length,
    advance(ms: number) {
      now += ms;
      const due = timers.filter((t) => t.at <= now);
      timers = timers.filter((t) => t.at > now);
      for (const t of due) t.run();
    },
  };
}

export interface FakeOpen extends MicrophoneSink {
  signal: AbortSignal;
  stopped: boolean;
  finishing: number;
}

/** `seconds` of a 220 Hz tone at `rate`, in the worklet's 2048-frame pieces. */
export function tone(sink: Pick<MicrophoneSink, "take">, seconds: number, rate = 48_000) {
  const total = Math.round(rate * seconds);
  for (let at = 0; at < total; at += 2048) {
    const n = Math.min(2048, total - at);
    sink.take(Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / rate)), rate);
  }
}

/**
 * A microphone that opens (or fails) when told. `finish` hands over
 * `tail` seconds more (what the audio thread still had) and resolves when
 * `release` is called, or at once if `holdFinish` is off.
 */
export function fakeMicrophone(options: { tail?: number; holdFinish?: boolean } = {}) {
  const opened: FakeOpen[] = [];
  let settle: { grant: () => void; reject: (e: unknown) => void } | null = null;
  let finished: (() => void) | null = null;
  const open: OpenMicrophone = (sink, signal) =>
    new Promise<Microphone>((resolve, reject) => {
      const entry: FakeOpen = { take: sink.take, ended: sink.ended, failed: sink.failed, signal, stopped: false, finishing: 0 };
      opened.push(entry);
      settle = {
        grant: () =>
          resolve({
            finish: () => {
              entry.finishing++;
              if (options.tail) tone(entry, options.tail);
              if (!options.holdFinish) return Promise.resolve();
              return new Promise<void>((done) => (finished = done));
            },
            stop() {
              entry.stopped = true;
            },
          }),
        reject,
      };
    });
  return {
    open,
    opened,
    last: () => opened.at(-1)!,
    grant: () => settle?.grant(),
    refuse: (name: string) => settle?.reject(Object.assign(new Error(name), { name })),
    /** Let a held `finish` resolve. */
    release: () => finished?.(),
    speak: (seconds: number, rate = 48_000) => tone(opened.at(-1)!, seconds, rate),
  };
}

export const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

export function setup(mic = fakeMicrophone(), answer: (wav: Uint8Array) => Promise<string> = async () => "hello there") {
  return { ...recorderOver(mic.open, answer), mic };
}

/** A recorder over any `open`, with what it reported, inserted and sent. */
export function recorderOver(open: OpenMicrophone, answer: (wav: Uint8Array) => Promise<string> = async () => "hello there") {
  const time = fakeClock();
  const states: VoiceState["kind"][] = [];
  const inserted: string[] = [];
  const sent: Uint8Array[] = [];
  const transcribe: Transcribe = (wav) => {
    sent.push(wav);
    return answer(wav);
  };
  const recorder = new VoiceRecorder({
    open,
    transcribe,
    insert: (text) => void inserted.push(text),
    onChange: (state) => void states.push(state.kind),
    clock: time.clock,
  });
  return { recorder, time, states, inserted, sent };
}

/** The seconds of 16 kHz audio a WAV file holds. */
export const secondsIn = (wav: Uint8Array) => new DataView(wav.buffer, wav.byteOffset).getUint32(40, true) / 32_000;
