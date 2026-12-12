import { expect, type Page } from "@playwright/test";

interface VoiceCapture {
  states: string[];
  wav: number[] | null;
  inserted: string[];
  failure: string | null;
}

const read = (page: Page) => page.evaluate(() => (window as unknown as { __voiceCapture: VoiceCapture }).__voiceCapture);

/** Record about 1.5 s on the capture page at `url` and return the WAV file it would have sent. */
export async function captureOnce(page: Page, url: string): Promise<Uint8Array> {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(url);
  await page.locator("#record").click();
  await expect.poll(async () => (await read(page)).states.at(-1)).toBe("recording");
  await page.waitForTimeout(1_500);
  await page.locator("#stop").click();
  await expect.poll(async () => (await read(page)).inserted).toEqual(["captured"]);
  const { wav, failure } = await read(page);
  expect(failure).toBeNull();
  expect(errors).toEqual([]);
  expect(wav).not.toBeNull();
  return Uint8Array.from(wav ?? []);
}

/** The header checked as the device checks it, and what the samples hold. */
export function readWav(bytes: Uint8Array): { seconds: number; peak: number; crossings: number } {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(String.fromCharCode(...bytes.slice(0, 4))).toBe("RIFF");
  expect(String.fromCharCode(...bytes.slice(8, 16))).toBe("WAVEfmt ");
  expect(view.getUint32(4, true)).toBe(bytes.length - 8);
  expect(view.getUint16(20, true)).toBe(1);
  expect(view.getUint16(22, true)).toBe(1);
  expect(view.getUint32(24, true)).toBe(16_000);
  expect(view.getUint16(34, true)).toBe(16);
  expect(String.fromCharCode(...bytes.slice(36, 40))).toBe("data");
  expect(view.getUint32(40, true)).toBe(bytes.length - 44);
  let peak = 0;
  let crossings = 0;
  // The side of zero the wave is on, changed only past ±500 so noise near zero is not counted.
  let side = 0;
  for (let at = 44; at + 1 < bytes.length; at += 2) {
    const sample = view.getInt16(at, true);
    peak = Math.max(peak, Math.abs(sample));
    const now = sample > 500 ? 1 : sample < -500 ? -1 : side;
    if (side !== 0 && now !== side) crossings++;
    side = now;
  }
  return { seconds: view.getUint32(40, true) / 32_000, peak, crossings };
}
