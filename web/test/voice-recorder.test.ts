// One voice input from the button to the text (`features/voice-input/recorder.ts`):
// press to start, press to stop, cancel to throw it away; 120 s stops it by
// itself and is transcribed; under half a second is refused with nothing
// sent; a refused microphone and a refused transcription each say so. The
// microphone, the clock and the device are fakes.
import assert from "node:assert/strict";
import test from "node:test";
import {
  MAX_RECORDING_MS,
  MAX_RECORDING_SAMPLES,
  type Microphone,
  type MicrophoneSink,
  type OpenMicrophone,
  type VoiceClock,
  VoiceRecorder,
  VoiceRefusal,
  type VoiceState,
} from "../src/features/voice-input/recorder.js";

/** A clock that moves only when told. */
function fakeClock() {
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

/** A microphone that opens (or fails) when told, and records what it was asked. */
function fakeMicrophone() {
  const opened: (MicrophoneSink & { stopped: boolean; signal: AbortSignal })[] = [];
  let settle: { grant: () => void; reject: (e: unknown) => void } | null = null;
  const open: OpenMicrophone = (sink, signal) =>
    new Promise<Microphone>((resolve, reject) => {
      const entry = { take: sink.take, ended: sink.ended, failed: sink.failed, stopped: false, signal };
      opened.push(entry);
      settle = {
        grant: () =>
          resolve({
            finish: async () => undefined,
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
    grant: () => settle?.grant(),
    refuse: (name: string) => settle?.reject(Object.assign(new Error(name), { name })),
    /** `seconds` of a tone at 48 kHz, as the worklet hands it over. */
    speak(seconds: number) {
      const last = opened.at(-1);
      const total = Math.round(48_000 * seconds);
      for (let at = 0; at < total; at += 2048) {
        const n = Math.min(2048, total - at);
        last?.take(Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / 48_000)), 48_000);
      }
    },
  };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

function setup(answer: (wav: Uint8Array) => Promise<string> = async () => "hello there") {
  const time = fakeClock();
  const mic = fakeMicrophone();
  const states: VoiceState["kind"][] = [];
  const inserted: string[] = [];
  const sent: Uint8Array[] = [];
  const signals: AbortSignal[] = [];
  const recorder = new VoiceRecorder({
    open: mic.open,
    transcribe: (wav, signal) => {
      sent.push(wav);
      signals.push(signal);
      return answer(wav);
    },
    insert: (text) => void inserted.push(text),
    onChange: (state) => void states.push(state.kind),
    clock: time.clock,
  });
  return { recorder, time, mic, states, inserted, sent, signals };
}

/** The seconds of 16 kHz audio a WAV file holds. */
const secondsIn = (wav: Uint8Array) => new DataView(wav.buffer, wav.byteOffset).getUint32(40, true) / 32_000;

test("press starts (asking for the microphone), press again stops, and the text goes to the cursor", async () => {
  const { recorder, mic, states, inserted, sent } = setup();
  recorder.press();
  assert.equal(recorder.state.kind, "starting");
  assert.equal(mic.opened.length, 1, "the microphone is asked for inside the press");
  mic.grant();
  await tick();
  assert.equal(recorder.state.kind, "recording");
  mic.speak(2);
  recorder.press();
  assert.equal(recorder.state.kind, "recording", "until the microphone's last piece is in");
  await tick();
  assert.equal(mic.opened[0]?.stopped, true, "stopping releases the microphone");
  assert.deepEqual(states, ["starting", "recording", "transcribing", "idle"]);
  assert.deepEqual(inserted, ["hello there"]);
  assert.equal(sent.length, 1);
  assert.ok(Math.abs(secondsIn(sent[0]!) - 2) < 0.01, `2 s of 16 kHz audio sent (${secondsIn(sent[0]!)})`);
});

test("cancel while recording throws the recording away: nothing is sent, the microphone is released", async () => {
  const { recorder, mic, inserted, sent } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(3);
  recorder.cancel();
  assert.equal(recorder.state.kind, "idle");
  assert.equal(mic.opened[0]?.stopped, true);
  mic.speak(1);
  await tick();
  assert.equal(sent.length, 0);
  assert.deepEqual(inserted, []);
});

test("cancel while transcribing drops the answer and aborts the request", async () => {
  let answer: (text: string) => void = () => {};
  const { recorder, mic, inserted, signals } = setup(() => new Promise((resolve) => (answer = resolve)));
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(1);
  recorder.press();
  await tick();
  assert.equal(recorder.state.kind, "transcribing");
  recorder.cancel();
  assert.equal(signals[0]?.aborted, true);
  answer("too late");
  await tick();
  assert.equal(recorder.state.kind, "idle");
  assert.deepEqual(inserted, [], "an answer after the cancel is not inserted");
});

test("cancel while the microphone is being asked for: the one that opens late is closed again", async () => {
  const { recorder, mic } = setup();
  recorder.press();
  recorder.cancel();
  mic.grant();
  await tick();
  assert.equal(recorder.state.kind, "idle");
  assert.equal(mic.opened[0]?.stopped, true);
});

test("at 120 s the recording stops by itself and is transcribed", async () => {
  const { recorder, mic, time, inserted, sent } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(5);
  time.advance(MAX_RECORDING_MS - 1);
  assert.equal(recorder.state.kind, "recording");
  time.advance(1);
  await tick();
  assert.notEqual(recorder.state.kind, "recording", "stopped by itself");
  assert.equal(mic.opened[0]?.stopped, true);
  await tick();
  assert.deepEqual(inserted, ["hello there"]);
  assert.equal(sent.length, 1);
  assert.equal(time.pending(), 0, "no timer left behind");
});

test("120 s of audio stops it too, and no more than 120 s is ever sent", async () => {
  const { recorder, mic, sent } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(121);
  await tick();
  assert.notEqual(recorder.state.kind, "recording", "stopped by itself");
  await tick();
  const view = new DataView(sent[0]!.buffer);
  assert.equal(view.getUint32(40, true), MAX_RECORDING_SAMPLES * 2, "exactly two minutes of samples");
  assert.equal(view.getUint32(4, true), sent[0]!.length - 8);
});

test("too short: under half a second is refused here, and nothing is sent", async () => {
  const { recorder, mic, sent, states } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(0.3);
  recorder.press();
  await tick();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "too_short" } });
  assert.equal(sent.length, 0);
  assert.deepEqual(states, ["starting", "recording", "error"]);
  // Half a second exactly is long enough.
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(0.5);
  recorder.press();
  await tick();
  assert.equal(sent.length, 1);
});

test("a microphone that stops on its own ends the recording: what was said is sent", async () => {
  const { recorder, mic, inserted } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(1.5);
  mic.opened[0]?.ended();
  await tick();
  assert.notEqual(recorder.state.kind, "recording");
  await tick();
  assert.deepEqual(inserted, ["hello there"]);
});

test("a refused microphone is its own state; a missing or broken one is a failure; press tries again", async () => {
  const { recorder, mic } = setup();
  recorder.press();
  mic.refuse("NotAllowedError");
  await tick();
  assert.deepEqual(recorder.state, { kind: "denied" });
  recorder.press();
  mic.refuse("NotFoundError");
  await tick();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "no_microphone" } });
  recorder.press();
  mic.refuse("NotReadableError");
  await tick();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "microphone_failed" } });
  recorder.press();
  assert.equal(recorder.state.kind, "starting");
});

test("a refused transcription keeps the device's code and words; an empty answer says nothing was heard", async () => {
  const refused = setup(async () => {
    throw new VoiceRefusal({ code: "invalid_key", detail: "Incorrect API key provided" });
  });
  refused.recorder.press();
  refused.mic.grant();
  await tick();
  refused.mic.speak(1);
  refused.recorder.press();
  await tick();
  assert.deepEqual(refused.recorder.state, { kind: "error", failure: { code: "invalid_key", detail: "Incorrect API key provided" } });
  assert.deepEqual(refused.inserted, []);

  const lost = setup(async () => {
    throw new TypeError("Failed to fetch");
  });
  lost.recorder.press();
  lost.mic.grant();
  await tick();
  lost.mic.speak(1);
  lost.recorder.press();
  await tick();
  assert.deepEqual(lost.recorder.state, { kind: "error", failure: { code: "unreachable" } });

  const silent = setup(async () => "   ");
  silent.recorder.press();
  silent.mic.grant();
  await tick();
  silent.mic.speak(1);
  silent.recorder.press();
  await tick();
  assert.deepEqual(silent.recorder.state, { kind: "error", failure: { code: "nothing_heard" } });
  assert.deepEqual(silent.inserted, []);
});

test("pressing while the microphone is asked for or while transcribing does nothing", async () => {
  const { recorder, mic } = setup(() => new Promise(() => {}));
  recorder.press();
  recorder.press();
  assert.equal(mic.opened.length, 1);
  mic.grant();
  await tick();
  mic.speak(1);
  recorder.press();
  recorder.press();
  await tick();
  recorder.press();
  assert.equal(recorder.state.kind, "transcribing");
  assert.equal(mic.opened.length, 1);
});
