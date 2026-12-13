import { expect, test, type Page } from "@playwright/test";

// The recording modal (`web/src/features/voice-input/voice-modal.tsx`) over
// the preview's synthetic microphone (`web/preview/fake-microphone.ts`, which
// speaks in syllables and phrases) and its mock transcription route:
// - the microphone opens it and starts recording: the waveform moves, the
//   clock runs, and the focus is on the stop button, 44px high; Enter stops;
//   the transcript goes in where the cursor was, not sent, and the focus
//   goes back to the field after it (a phone leaves the keyboard down);
// - the waveform is thin bars, a dot where it was quiet and tall for a
//   stressed word;
// - the focus stays in it: Tab goes round its own controls;
// - a press on the backdrop does not close it; × throws the recording away,
//   nothing is sent, and the focus goes back to the field;
// - a failure stays in it: "record again" records anew, "close" leaves the
//   message as it was;
// - with less motion asked for, a level bar stands in for the waveform;
// - a centred dialog on a desktop, a sheet along the bottom on a phone, and
//   along the bottom of the preview's framed phone, not of the window.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const composer = (page: Page) => page.locator("textarea");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

async function open(page: Page, scenario = "voice-idle"): Promise<void> {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function startRecording(page: Page): Promise<void> {
  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
}

/** The waveform's canvas, as painted just now. */
const painted = (page: Page) => modal(page).locator("[data-voice-waveform] canvas").evaluate((canvas) => (canvas as HTMLCanvasElement).toDataURL());

/** The bars on the waveform's canvas, left to right along its middle line: each one's width and height in CSS pixels. */
const barsPainted = (page: Page) =>
  modal(page)
    .locator("[data-voice-waveform] canvas")
    .evaluate((canvas) => {
      const c = canvas as HTMLCanvasElement;
      const ratio = c.width / c.clientWidth;
      const { data, width, height } = c.getContext("2d")!.getImageData(0, 0, c.width, c.height);
      const inked = (x: number, y: number) => data[(y * width + x) * 4 + 3]! > 128;
      const middle = Math.floor(height / 2);
      const bars: { width: number; height: number }[] = [];
      for (let x = 0; x < width; x++) {
        if (!inked(x, middle)) continue;
        let end = x;
        while (end + 1 < width && inked(end + 1, middle)) end++;
        const centre = Math.floor((x + end) / 2);
        let top = middle;
        let bottom = middle;
        while (top > 0 && inked(centre, top - 1)) top--;
        while (bottom + 1 < height && inked(centre, bottom + 1)) bottom++;
        bars.push({ width: (end - x + 1) / ratio, height: (bottom - top + 1) / ratio });
        x = end;
      }
      return bars;
    });

test("the microphone opens the modal and records; Enter stops, and the transcript goes in where the cursor was", async ({ page, isMobile }) => {
  await open(page);
  await composer(page).fill("please fix the bug");
  await composer(page).evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(11, 11));
  const turns = await page.locator("[data-ti]").count();

  await startRecording(page);
  await expect(modal(page)).toHaveAttribute("role", "dialog");
  const stop = modal(page).locator("[data-voice-stop]");
  await expect(stop).toBeFocused();
  expect((await stop.boundingBox())!.height).toBeGreaterThanOrEqual(44);

  // The waveform takes in what the microphone hears, and its canvas moves frame by frame.
  const waveform = modal(page).locator("[data-voice-waveform]");
  await expect.poll(async () => Number(await waveform.getAttribute("data-bars"))).toBeGreaterThan(10);
  const before = await painted(page);
  await page.waitForTimeout(200);
  expect(await painted(page)).not.toBe(before);
  await expect(modal(page).locator("[data-voice-clock]")).toContainText(/^0:0[1-9] \/ 2:00$/);

  await page.keyboard.press("Enter");
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
  await expect(composer(page)).toHaveValue(`please fix ${TRANSCRIPT} the bug`);
  await expect(modal(page)).toHaveCount(0);
  expect(await page.locator("[data-ti]").count()).toBe(turns);
  if (isMobile) {
    await expect(composer(page)).not.toBeFocused();
    return;
  }
  await expect(composer(page)).toBeFocused();
  // Right after the transcript (or the space that keeps it apart from what follows).
  const caret = await composer(page).evaluate((area) => (area as HTMLTextAreaElement).selectionStart);
  const after = `please fix ${TRANSCRIPT}`.length;
  expect(caret === after || caret === after + 1, `the cursor at ${caret}, after the transcript at ${after}`).toBe(true);
});

test("the focus stays in the modal: Tab goes round its own controls", async ({ page }) => {
  await open(page);
  await startRecording(page);
  // Past the last control the focus passes a guard, which hands it back to the first one a frame later.
  for (const key of ["Tab", "Tab", "Tab", "Shift+Tab", "Shift+Tab", "Shift+Tab"]) {
    await page.keyboard.press(key);
    await expect.poll(() => modal(page).evaluate((box) => box.contains(document.activeElement)), { message: `after ${key}` }).toBe(true);
  }
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
});

test("a press on the backdrop does not close it; × throws the recording away and sends nothing", async ({ page, isMobile }) => {
  await open(page);
  await composer(page).fill("draft");
  await startRecording(page);
  await page.waitForTimeout(600);
  const backdrop = page.locator("[data-voice-backdrop]");
  await expect(backdrop).toBeVisible();
  await page.mouse.click(8, 8);
  await page.waitForTimeout(400);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");

  await modal(page).locator("[data-voice-cancel]").click();
  await expect(modal(page)).toHaveCount(0);
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await page.waitForTimeout(800);
  expect(await uploads(page)).toBe(0);
  await expect(composer(page)).toHaveValue("draft");
  // Back in the field it was opened from (a phone leaves the keyboard down).
  if (isMobile) await expect(composer(page)).not.toBeFocused();
  else await expect(composer(page)).toBeFocused();
});

test("a failure stays in the modal: record again records anew, and close leaves the message as it was", async ({ page }) => {
  // The scenario records once by itself and is refused.
  await open(page, "voice-error");
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
  await modal(page).locator("[data-voice-close]").click();
  await expect(modal(page)).toHaveCount(0);

  await composer(page).fill("keep every word of this");
  await startRecording(page);
  await page.waitForTimeout(900);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
  await expect(modal(page).locator("[data-voice-again]")).toBeFocused();

  await modal(page).locator("[data-voice-again]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await page.waitForTimeout(900);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
  expect(await uploads(page)).toBe(3);

  await modal(page).locator("[data-voice-close]").click();
  await expect(modal(page)).toHaveCount(0);
  await expect(composer(page)).toHaveValue("keep every word of this");
});

test("with less motion asked for, a level bar stands in for the scrolling waveform", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  // The scenario records by itself, long enough to fill the waveform.
  await open(page, "voice-recording");
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(modal(page).locator("[data-voice-waveform]")).toHaveCount(0);
  const meter = modal(page).locator("[data-voice-meter]");
  await expect(meter).toBeVisible();
  await expect(meter).toHaveAttribute("role", "meter");
  await expect.poll(async () => Number(await meter.getAttribute("aria-valuenow"))).toBeGreaterThan(0);
});

test("the waveform is thin bars: a dot where it was quiet, tall for a stressed word", async ({ page }) => {
  // The scenario records by itself; the synthetic voice pauses between phrases and stresses some words.
  await open(page, "voice-recording");
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect
    .poll(
      async () => {
        const bars = await barsPainted(page);
        const heights = bars.map((bar) => bar.height);
        return {
          many: bars.length >= 30,
          thin: bars.every((bar) => bar.width <= 4),
          dots: heights.some((height) => height <= 4),
          tall: heights.some((height) => height >= 40),
        };
      },
      { timeout: 10_000 },
    )
    .toEqual({ many: true, thin: true, dots: true, tall: true });
});

test("a centred dialog on a desktop, a sheet along the bottom on a phone", async ({ page, isMobile }) => {
  await open(page);
  await startRecording(page);
  const box = (await modal(page).boundingBox())!;
  const view = page.viewportSize()!;
  if (isMobile) {
    expect(Math.round(box.width)).toBe(view.width);
    expect(Math.abs(box.y + box.height - view.height)).toBeLessThanOrEqual(2);
  } else {
    expect(Math.abs(box.x + box.width / 2 - view.width / 2)).toBeLessThanOrEqual(1);
    expect(box.width).toBeLessThanOrEqual(26 * 16 + 1);
  }
});

test("in the preview's framed phone, the sheet stays inside the frame", async ({ page, isMobile }) => {
  test.skip(isMobile, "the frame is a desktop window's view of a phone");
  await page.goto("/?scenario=voice-recording&viewport=mobile&theme=light&lang=en&chrome=0");
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  const frame = (await page.locator(".dp-preview-frame").boundingBox())!;
  const sheet = (await modal(page).boundingBox())!;
  expect(sheet.x).toBeGreaterThanOrEqual(frame.x);
  expect(sheet.x + sheet.width).toBeLessThanOrEqual(frame.x + frame.width);
  expect(Math.abs(sheet.y + sheet.height - (frame.y + frame.height))).toBeLessThanOrEqual(2);
});
