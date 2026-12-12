import { expect, test, type Page } from "@playwright/test";
import { captureOnce, readWav } from "./voice-capture";

// Voice input in the session composer, over the preview's synthetic
// microphone (`web/preview/fake-microphone.ts`) and its mock transcription
// route (`web/fixtures/voice.ts`): press to record, press to stop, and the
// transcript goes in at the cursor without being sent; a refusal keeps what
// was typed and says why; Esc throws a recording away; a refused microphone,
// a page that cannot record, a device with no provider and one whose list
// cannot be read each say so.
//
// Then the real capture path: a tone through `getUserMedia`, the audio
// worklet and the resampler to the WAV file the composer would send
// (`web/test/playwright/voice-capture.html`; Chromium's own fake capture
// device is in `voice-capture.spec.ts`).

const TRANSCRIPT = "check why the login page answers 500 after the session expires";

async function open(page: Page, scenario: string): Promise<void> {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-button]")).toBeVisible();
  // A driven scenario is in its state once the preview's driver lets go.
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

const composer = (page: Page) => page.locator("textarea");
const state = (page: Page) => page.locator("[data-voice-state]");
const notice = (page: Page) => page.locator("[data-voice-notice]");

/** Put the cursor at `at` in the composer. */
async function caret(page: Page, at: number): Promise<void> {
  await composer(page).evaluate((element, offset) => {
    const area = element as HTMLTextAreaElement;
    area.focus();
    area.setSelectionRange(offset, offset);
  }, at);
}

async function record(page: Page, ms: number): Promise<void> {
  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(state(page)).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(ms);
  await page.locator('[data-voice-state="recording"] [data-voice-button]').click();
}

test("the transcript goes in at the cursor and is not sent", async ({ page }) => {
  await open(page, "voice-idle");
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await composer(page).fill("please fix the bug");
  await caret(page, "please fix ".length);
  const turns = await page.locator("[data-ti]").count();

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(state(page)).toHaveAttribute("data-voice-state", "recording");
  // The live dot and the running time, × and stop.
  await expect(page.locator('[data-voice-state="recording"]')).toContainText(/0:0\d/);
  await expect(page.locator("[data-voice-cancel]")).toBeVisible();
  await page.waitForTimeout(1_200);
  await page.locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state(page)).toHaveAttribute("data-voice-state", "transcribing");
  await expect(composer(page)).toHaveValue(`please fix ${TRANSCRIPT} the bug`);
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await expect(notice(page)).toHaveCount(0);
  // Not sent: the composer still holds it and the transcript has no new turn.
  expect(await page.locator("[data-ti]").count()).toBe(turns);
});

test("a refused transcription keeps what was typed and says why, with the way to Settings", async ({ page }) => {
  // The scenario records once by itself; then a second recording with text in the composer.
  await open(page, "voice-error");
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "invalid_key");
  await page.getByRole("button", { name: "dismiss" }).click();
  await expect(notice(page)).toHaveCount(0);

  await composer(page).fill("keep every word of this");
  await caret(page, 4);
  await record(page, 900);
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "invalid_key");
  await expect(notice(page)).toHaveAttribute("role", "alert");
  await expect(notice(page)).toContainText("Incorrect API key provided");
  await expect(composer(page)).toHaveValue("keep every word of this");
  await notice(page).getByRole("button", { name: /Settings/ }).click();
  await expect(page).toHaveURL(/\/settings\?section=voice/);
});

test("each representative refusal has its own words", async ({ page }) => {
  for (const [scenario, code] of [
    ["voice-error-credit", "out_of_credit"],
    ["voice-error-network", "network"],
    ["voice-too-short", "too_short"],
  ] as const) {
    await open(page, scenario);
    await expect(notice(page)).toHaveAttribute("data-voice-notice", code);
    await expect(notice(page)).not.toHaveText("");
    await expect(composer(page)).toHaveValue("");
  }
});

test("Esc throws a recording away", async ({ page }) => {
  // The scenario has pressed the button by itself.
  await open(page, "voice-recording");
  await expect(state(page)).toHaveAttribute("data-voice-state", "recording");
  await composer(page).fill("draft");
  await page.keyboard.press("Escape");
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await expect(composer(page)).toHaveValue("draft");
  await expect(notice(page)).toHaveCount(0);
});

test("a refused microphone is struck through and says how to allow it", async ({ page }) => {
  await open(page, "voice-mic-denied");
  await expect(state(page)).toHaveAttribute("data-voice-state", "denied");
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "denied");
  await expect(notice(page)).toHaveAttribute("role", "alert");
});

test("on an insecure page the button is greyed and says why", async ({ page }) => {
  await open(page, "voice-insecure");
  await expect(state(page)).toHaveAttribute("data-voice-state", "unavailable-insecure");
  await expect(page.locator("[data-voice-button]")).toHaveAttribute("aria-disabled", "true");
  await expect(page.locator("[data-voice-button]")).toHaveClass(/(^|\s)opacity-40(\s|$)/);
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "insecure");
});

test("with no provider the button leads to Settings › Voice input", async ({ page }) => {
  await open(page, "voice-no-provider");
  await expect(state(page)).toHaveAttribute("data-voice-state", "unavailable-no_provider");
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "no_provider");
  await notice(page).getByRole("button", { name: /Settings/ }).click();
  await expect(page).toHaveURL(/\/settings\?section=voice/);
});

test("a device whose provider list cannot be read: the button records nothing and says so, with a retry", async ({ page }) => {
  // The scenario has pressed the button by itself.
  await open(page, "voice-unreachable");
  await expect(state(page)).toHaveAttribute("data-voice-state", "unavailable-unreachable");
  await expect(page.locator("[data-voice-button]")).toHaveAttribute("aria-disabled", "true");
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "unreachable");
  await expect(notice(page)).toHaveAttribute("role", "alert");
  await expect(notice(page).getByRole("button", { name: "retry" })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.dataset.previewMicrophone ?? null)).toBeNull();
});

test("records through the audio worklet into a 16 kHz mono WAV file at the pitch it heard", async ({ page }) => {
  const wav = await captureOnce(page, "/test/playwright/voice-capture.html?microphone=synthetic");
  const { seconds, peak, crossings } = readWav(wav);
  expect(seconds).toBeGreaterThan(1.2);
  expect(seconds).toBeLessThan(2.5);
  expect(peak).toBeGreaterThan(5_000);
  // 440 Hz crosses zero 880 times a second: resampled from whatever rate the
  // browser records at, the pitch is the same.
  expect(Math.abs(crossings / seconds / 2 - 440)).toBeLessThan(15);
});
