/*
 * A recording as the transcription route takes it: a WAV file of 16 kHz mono
 * 16-bit PCM, made here, so every provider gets the one format and the device
 * converts nothing. The server reads the header strictly: the RIFF size is the
 * file's, one `fmt ` chunk and then one `data` chunk.
 */

/** The rate every recording is sent at. */
export const VOICE_SAMPLE_RATE = 16_000;

/** Samples in [-1, 1] as 16-bit PCM: clamped, scaled and rounded; anything not a number is silence. */
export function toPcm16(samples: Float32Array): Int16Array {
  const out = new Int16Array(samples.length);
  for (let i = 0; i < samples.length; i++) {
    const s = samples[i] ?? 0;
    if (Number.isNaN(s)) continue;
    const clamped = Math.max(-1, Math.min(1, s));
    out[i] = Math.round(clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff);
  }
  return out;
}

function ascii(out: Uint8Array, at: number, word: string): void {
  for (let i = 0; i < word.length; i++) out[at + i] = word.charCodeAt(i);
}

/**
 * `pcm`, 16-bit mono samples at `rate` (one array, or the pieces a recording
 * was taken in, in order), as a WAV file: the 44-byte header, then the
 * samples little-endian.
 */
export function encodeWav(pcm: Int16Array | readonly Int16Array[], rate: number = VOICE_SAMPLE_RATE): Uint8Array<ArrayBuffer> {
  const pieces = pcm instanceof Int16Array ? [pcm] : pcm;
  const dataBytes = pieces.reduce((n, piece) => n + piece.length, 0) * 2;
  const out = new Uint8Array(44 + dataBytes);
  const view = new DataView(out.buffer);
  ascii(out, 0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  ascii(out, 8, "WAVE");
  ascii(out, 12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, rate, true);
  view.setUint32(28, rate * 2, true); // bytes a second
  view.setUint16(32, 2, true); // bytes a sample frame
  view.setUint16(34, 16, true); // bits a sample
  ascii(out, 36, "data");
  view.setUint32(40, dataBytes, true);
  let at = 44;
  for (const piece of pieces) {
    for (let i = 0; i < piece.length; i++, at += 2) view.setInt16(at, piece[i] ?? 0, true);
  }
  return out;
}
