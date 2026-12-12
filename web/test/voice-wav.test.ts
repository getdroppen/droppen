// A recording as the transcription route takes it (`features/voice-input/wav.ts`):
// 16 kHz mono 16-bit PCM in a WAV file whose header the server reads strictly
// — the RIFF size is the file's, one `fmt ` chunk, then one `data` chunk.
import assert from "node:assert/strict";
import test from "node:test";
import { encodeWav, toPcm16, VOICE_SAMPLE_RATE } from "../src/features/voice-input/wav.js";

const ascii = (bytes: Uint8Array, at: number, n: number) => String.fromCharCode(...bytes.subarray(at, at + n));

test("the header says 16 kHz, mono, 16-bit PCM, and every size is the file's", () => {
  const wav = encodeWav(new Int16Array([1, -1, 300, -300, 32767]));
  const view = new DataView(wav.buffer);
  assert.equal(wav.length, 44 + 10);
  assert.equal(ascii(wav, 0, 4), "RIFF");
  assert.equal(view.getUint32(4, true), wav.length - 8, "the RIFF size is the file less its first 8 bytes");
  assert.equal(ascii(wav, 8, 4), "WAVE");
  assert.equal(ascii(wav, 12, 4), "fmt ");
  assert.equal(view.getUint32(16, true), 16, "a 16-byte fmt chunk");
  assert.equal(view.getUint16(20, true), 1, "PCM");
  assert.equal(view.getUint16(22, true), 1, "one channel");
  assert.equal(view.getUint32(24, true), VOICE_SAMPLE_RATE);
  assert.equal(VOICE_SAMPLE_RATE, 16_000);
  assert.equal(view.getUint32(28, true), 32_000, "bytes a second");
  assert.equal(view.getUint16(32, true), 2, "bytes a frame");
  assert.equal(view.getUint16(34, true), 16, "bits a sample");
  assert.equal(ascii(wav, 36, 4), "data", "the data chunk comes right after fmt, and nothing else");
  assert.equal(view.getUint32(40, true), 10);
  assert.deepEqual(
    [0, 1, 2, 3, 4].map((i) => view.getInt16(44 + i * 2, true)),
    [1, -1, 300, -300, 32767],
    "the samples, little-endian",
  );
});

test("the pieces a recording was taken in make one data chunk, in order", () => {
  const whole = encodeWav(new Int16Array([5, 6, 7, 8, 9]));
  const pieces = encodeWav([new Int16Array([5, 6]), new Int16Array([]), new Int16Array([7, 8, 9])]);
  assert.deepEqual(pieces, whole);
  const empty = encodeWav([]);
  assert.equal(empty.length, 44);
  assert.equal(new DataView(empty.buffer).getUint32(4, true), 36);
});

test("samples become 16-bit PCM: scaled, rounded, clamped, and anything not a number is silence", () => {
  assert.deepEqual([...toPcm16(new Float32Array([0, 1, -1, 0.5, -0.5, 2, -3, Number.NaN]))], [0, 32767, -32768, 16384, -16384, 32767, -32768, 0]);
});

test("two minutes of samples is a file the route takes: under 4 MiB", () => {
  const wav = encodeWav(new Int16Array(120 * VOICE_SAMPLE_RATE));
  assert.equal(wav.length, 44 + 120 * 32_000);
  assert.ok(wav.length <= 4 * 1024 * 1024);
});
