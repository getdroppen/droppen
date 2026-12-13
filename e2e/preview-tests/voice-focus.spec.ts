import { expect, test, type Locator, type Page } from "@playwright/test";

// Where the recording modal leaves the focus, on a phone as on a desktop,
// over the preview's synthetic microphone and its mock transcription route:
// - closed with a transcript, the focus is back in the field it was opened
//   from, the cursor right after the transcript: a second recording, the
//   field not touched in between, goes in right after the first (pressed
//   with a tap where the screen takes touch);
// - closed by cancel or Esc, the focus is back in the field with the
//   selection as it was;
// - Safari does not focus a button it presses: the focus falls back on the
//   modal's box (a click dispatched here, which moves no focus, the box
//   focused as Safari leaves it). A failure gives the focus to "record
//   again", a recording begun again to "stop", so that Enter and Space go on
//   working.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const composer = (page: Page) => page.locator("textarea");
const microphone = (page: Page) => page.locator("html");
const selection = (page: Page) =>
  composer(page).evaluate((area) => [(area as HTMLTextAreaElement).selectionStart, (area as HTMLTextAreaElement).selectionEnd]);

async function open(page: Page, scenario = "voice-idle"): Promise<void> {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

/** A draft with "OLD" selected in it. */
async function draft(page: Page): Promise<void> {
  await composer(page).fill("draft OLD suffix");
  await composer(page).evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 9));
}

async function startRecording(page: Page, press: (target: Locator) => Promise<void>): Promise<void> {
  await press(page.locator("[data-voice-ready] [data-voice-button]"));
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
}

/** Where Safari leaves the focus after a press in the modal, and a click that moves none. */
async function pressFromTheBox(page: Page, selector: string): Promise<void> {
  await modal(page).evaluate((box) => (box as HTMLElement).focus());
  await expect(modal(page)).toBeFocused();
  await modal(page).locator(selector).dispatchEvent("click");
}

test("a transcript puts the focus back after it, and a second recording goes in right after the first", async ({ page, hasTouch }) => {
  const press = (target: Locator) => (hasTouch ? target.tap() : target.click());
  await open(page);
  await draft(page);
  await startRecording(page, press);
  await page.waitForTimeout(900);
  await press(modal(page).locator("[data-voice-stop]"));
  await expect(composer(page)).toHaveValue(`draft ${TRANSCRIPT} suffix`);
  await expect(modal(page)).toHaveCount(0);
  await expect(composer(page)).toBeFocused();
  const [first] = await selection(page);
  expect(first).toBe(`draft ${TRANSCRIPT}`.length);

  // The field not touched: the next recording goes in where the cursor is.
  await startRecording(page, press);
  await page.waitForTimeout(900);
  await press(modal(page).locator("[data-voice-stop]"));
  await expect(composer(page)).toHaveValue(`draft ${TRANSCRIPT} ${TRANSCRIPT} suffix`);
  await expect(modal(page)).toHaveCount(0);
  await expect(composer(page)).toBeFocused();
  const [second] = await selection(page);
  expect(second).toBe(`draft ${TRANSCRIPT} ${TRANSCRIPT}`.length);
});

for (const how of ["cancel", "Esc"] as const) {
  test(`${how} puts the focus back in the field with the selection as it was`, async ({ page, hasTouch }) => {
    const press = (target: Locator) => (hasTouch ? target.tap() : target.click());
    await open(page);
    await draft(page);
    await startRecording(page, press);
    await page.waitForTimeout(600);
    if (how === "cancel") await press(modal(page).locator("[data-voice-discard]"));
    else await page.keyboard.press("Escape");
    await expect(modal(page)).toHaveCount(0);
    await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
    await expect(composer(page)).toHaveValue("draft OLD suffix");
    await expect(composer(page)).toBeFocused();
    expect(await selection(page)).toEqual([6, 9]);
  });
}

for (const key of ["Enter", "Space"] as const) {
  test(`left on the modal's box, the focus goes to record again on a failure and to stop once it records again: ${key} goes on working`, async ({ page }) => {
    // The scenario records once by itself and is refused.
    await open(page, "voice-error");
    await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
    await modal(page).locator("[data-voice-close]").click();
    await expect(modal(page)).toHaveCount(0);

    await composer(page).fill("keep every word of this");
    await startRecording(page, (target) => target.click());
    await page.waitForTimeout(900);
    await pressFromTheBox(page, "[data-voice-stop]");
    await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
    await expect(modal(page).locator("[data-voice-again]")).toBeFocused();
    await page.keyboard.press(key);
    await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
    await expect(modal(page).locator("[data-voice-stop]")).toBeFocused();

    // Record again pressed the Safari way: the recording begun again has the focus on stop.
    await page.waitForTimeout(900);
    await page.keyboard.press(key);
    await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
    await pressFromTheBox(page, "[data-voice-again]");
    await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
    await expect(modal(page).locator("[data-voice-stop]")).toBeFocused();
    await page.waitForTimeout(900);
    await page.keyboard.press(key);
    await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");

    await modal(page).locator("[data-voice-close]").click();
    await expect(modal(page)).toHaveCount(0);
    await expect(composer(page)).toHaveValue("keep every word of this");
  });
}
