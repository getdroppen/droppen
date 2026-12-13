import { expect, test, type Page } from "@playwright/test";

// The recording modal's "cancel" button (`web/src/features/voice-input/voice-modal.tsx`)
// over the preview's synthetic microphone and its mock transcription route,
// which holds each answer 2.5 s:
// - beside "stop and transcribe", to its left, both 44px high;
// - while recording: the microphone let go, nothing sent, the message as it
//   was, and the focus back in the field (a phone leaves the keyboard down);
// - while transcribing: the answer is thrown away, nothing is typed in.
// Cancelling while the microphone is asked for is in `web/test/voice-cancel.test.tsx`
// (the preview's microphone answers at once). And each of the waveform's
// looks (`?wave=a|b|c`) paints its canvas.

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const composer = (page: Page) => page.locator("textarea");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

async function open(page: Page, query = "scenario=voice-idle"): Promise<void> {
  await page.goto(`/?${query}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function startRecording(page: Page): Promise<void> {
  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
}

test("cancel sits left of stop, both 44px high; while recording it lets the microphone go and sends nothing", async ({ page, isMobile }) => {
  await open(page);
  await composer(page).fill("draft");
  await startRecording(page);
  const cancel = modal(page).locator("[data-voice-discard]");
  const stop = modal(page).locator("[data-voice-stop]");
  const [left, right] = [(await cancel.boundingBox())!, (await stop.boundingBox())!];
  expect(left.x + left.width).toBeLessThanOrEqual(right.x);
  expect(Math.abs(left.y - right.y)).toBeLessThanOrEqual(1);
  expect(left.height).toBeGreaterThanOrEqual(44);
  expect(right.height).toBeGreaterThanOrEqual(44);
  await expect(stop).toBeFocused();

  await page.waitForTimeout(600);
  await cancel.click();
  await expect(modal(page)).toHaveCount(0);
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await page.waitForTimeout(800);
  expect(await uploads(page)).toBe(0);
  await expect(composer(page)).toHaveValue("draft");
  if (isMobile) await expect(composer(page)).not.toBeFocused();
  else await expect(composer(page)).toBeFocused();
});

test("cancel while transcribing: the answer is thrown away, and nothing is typed in", async ({ page }) => {
  await open(page);
  await composer(page).fill("draft");
  await startRecording(page);
  await page.waitForTimeout(900);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
  expect(await uploads(page)).toBe(1);

  await modal(page).locator("[data-voice-discard]").click();
  await expect(modal(page)).toHaveCount(0);
  // Past the route's 2.5 s hold: the answer has come back (or would have).
  await page.waitForTimeout(3_000);
  await expect(composer(page)).toHaveValue("draft");
  expect(await uploads(page)).toBe(1);
});

for (const [wave, look] of [
  ["a", "bars"],
  ["b", "envelope"],
  ["c", "pulse"],
] as const) {
  test(`the waveform's look ${wave} (${look}) paints its canvas`, async ({ page }) => {
    await open(page, `scenario=voice-recording&wave=${wave}`);
    const waveform = modal(page).locator("[data-voice-waveform]");
    await expect(waveform).toHaveAttribute("data-wave", look);
    // Something drawn: some pixel of the canvas is not blank.
    await expect
      .poll(() =>
        waveform.locator("canvas").evaluate((canvas) => {
          const c = canvas as HTMLCanvasElement;
          const pixels = c.getContext("2d")!.getImageData(0, 0, c.width, c.height).data;
          for (let i = 3; i < pixels.length; i += 4) if (pixels[i]! > 0) return true;
          return false;
        }),
      )
      .toBe(true);
  });
}
