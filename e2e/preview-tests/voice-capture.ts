import { expect, type Page } from "@playwright/test";

/** Samples a second in the file a recording is sent as. */
const WAV_RATE = 16_000;

interface VoiceCapture {
  states: string[];
  wav: number[] | null;
  inserted: string[];
  failure: string | null;
}

const read = (page: Page) => page.evaluate(() => (window as unknown as { __voiceCapture: VoiceCapture }).__voiceCapture);

/**
 * Record about 1.5 s on the capture page at `url` and return the WAV file it
 * would have sent. With the page's synthetic tone they are seconds of the tone's
 * own clock: on a busy machine a browser's audio falls behind the wall clock,
 * and less than was waited for would have been played.
 */
export async function captureOnce(page: Page, url: string): Promise<Uint8Array> {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(url);
  await page.locator("#record").click();
  await expect.poll(async () => (await read(page)).states.at(-1)).toBe("recording");
  const elapsed = await page.evaluateHandle(() => {
    const tone = (window as unknown as { __voiceSources: AudioContext[] }).__voiceSources.at(-1);
    const now = () => tone?.currentTime ?? performance.now() / 1000;
    const from = now();
    return { seconds: () => now() - from };
  });
  await page.waitForFunction((since) => since.seconds() >= 1.5, elapsed, { timeout: 15_000 });
  await page.locator("#stop").click();
  await expect.poll(async () => (await read(page)).inserted).toEqual(["captured"]);
  const { wav, failure } = await read(page);
  expect(failure).toBeNull();
  expect(errors).toEqual([]);
  expect(wav).not.toBeNull();
  return Uint8Array.from(wav ?? []);
}

/** The header checked as the device checks it, and what the samples hold. */
export function readWav(bytes: Uint8Array): { seconds: number; peak: number; samples: number[] } {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(String.fromCharCode(...bytes.slice(0, 4))).toBe("RIFF");
  expect(String.fromCharCode(...bytes.slice(8, 16))).toBe("WAVEfmt ");
  expect(view.getUint32(4, true)).toBe(bytes.length - 8);
  expect(view.getUint16(20, true)).toBe(1);
  expect(view.getUint16(22, true)).toBe(1);
  expect(view.getUint32(24, true)).toBe(WAV_RATE);
  expect(view.getUint16(34, true)).toBe(16);
  expect(String.fromCharCode(...bytes.slice(36, 40))).toBe("data");
  expect(view.getUint32(40, true)).toBe(bytes.length - 44);
  const samples: number[] = [];
  for (let at = 44; at + 1 < bytes.length; at += 2) samples.push(view.getInt16(at, true));
  const peak = samples.reduce((most, sample) => Math.max(most, Math.abs(sample)), 0);
  return { seconds: samples.length / WAV_RATE, peak, samples };
}

/**
 * The steady tone in `samples`: its pitch, and for how many seconds it sounds.
 *
 * The pitch is that of its middle cycle, not cycles over the whole length: a
 * recording begins with silence until the browser hands over the first sound
 * (tens of milliseconds, more on a busy machine), and that would lower it.
 */
export function readTone(samples: readonly number[]): { pitch: number; sounds: number } {
  // Where the wave rises through zero, to a fraction of a sample. It has been
  // below -500 since the last time, so noise near zero is not counted.
  const rises: number[] = [];
  let below = false;
  let before = 0;
  samples.forEach((sample, at) => {
    if (sample < -500) below = true;
    if (below && before < 0 && sample >= 0) {
      rises.push(at - sample / (sample - before));
      below = false;
    }
    before = sample;
  });
  const cycles = rises.slice(1).map((rise, i) => rise - rises[i]!);
  const middle = cycles.sort((a, b) => a - b)[Math.floor(cycles.length / 2)] ?? Number.NaN;
  return { pitch: WAV_RATE / middle, sounds: (rises.length * middle) / WAV_RATE };
}
