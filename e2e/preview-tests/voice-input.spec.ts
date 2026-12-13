import { expect, test, type Page } from "@playwright/test";
import { captureOnce, readWav } from "./voice-capture";

// Voice input in the session composer, over the preview's synthetic
// microphone (`web/preview/fake-microphone.ts`) and its mock transcription
// route (`web/fixtures/voice.ts`): the microphone opens the recording modal,
// its stop button sends the recording, and the transcript goes in at the
// cursor without being sent; a refusal keeps what was typed and says why, in
// the modal; Esc throws a recording away; a refused microphone says so in the
// modal; a page that cannot record, a device with no provider and one whose
// list cannot be read say so under the composer and open no modal. The
// modal's own behaviour is in `voice-modal.spec.ts`.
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
/** The composer's button's state: the modal's while that is open. */
const state = (page: Page) => page.locator("[data-composer] [data-voice-state]");
const modal = (page: Page) => page.locator("[data-voice-dialog]");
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
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(ms);
  await modal(page).locator("[data-voice-stop]").click();
}

test("the transcript goes in at the cursor and is not sent", async ({ page }) => {
  await open(page, "voice-idle");
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await composer(page).fill("please fix the bug");
  await caret(page, "please fix ".length);
  const turns = await page.locator("[data-ti]").count();

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  // In the modal: the running time, × and stop.
  await expect(modal(page).locator("[data-voice-clock]")).toContainText(/0:0\d/);
  await expect(modal(page).locator("[data-voice-cancel]")).toBeVisible();
  await page.waitForTimeout(1_200);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
  await expect(composer(page)).toHaveValue(`please fix ${TRANSCRIPT} the bug`);
  await expect(modal(page)).toHaveCount(0);
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await expect(notice(page)).toHaveCount(0);
  // Not sent: the composer still holds it and the transcript has no new turn.
  expect(await page.locator("[data-ti]").count()).toBe(turns);
});

test("a refused transcription keeps what was typed and says why, with the way to Settings", async ({ page }) => {
  // The scenario records once by itself; then a second recording with text in the composer.
  await open(page, "voice-error");
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "invalid_key");
  await modal(page).locator("[data-voice-close]").click();
  await expect(modal(page)).toHaveCount(0);

  await composer(page).fill("keep every word of this");
  await caret(page, 4);
  await record(page, 900);
  const refused = modal(page).locator("[data-voice-notice]");
  await expect(refused).toHaveAttribute("data-voice-notice", "invalid_key");
  await expect(refused).toHaveAttribute("role", "alert");
  await expect(refused).toContainText("Incorrect API key provided");
  await expect(composer(page)).toHaveValue("keep every word of this");
  await refused.getByRole("button", { name: /Settings/ }).click();
  await expect(page).toHaveURL(/\/settings\?section=voice/);
  await expect(modal(page)).toHaveCount(0);
});

test("each representative refusal has its own words", async ({ page }) => {
  for (const [scenario, code] of [
    ["voice-error-credit", "out_of_credit"],
    ["voice-error-network", "network"],
    ["voice-too-short", "too_short"],
  ] as const) {
    await open(page, scenario);
    await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", code);
    await expect(modal(page).locator("[data-voice-notice]")).not.toHaveText("");
    await expect(composer(page)).toHaveValue("");
  }
});

test("Esc throws a recording away", async ({ page }) => {
  await open(page, "voice-idle");
  await composer(page).fill("draft");
  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(800);
  await page.keyboard.press("Escape");
  await expect(modal(page)).toHaveCount(0);
  await expect(state(page)).toHaveAttribute("data-voice-state", "idle");
  await expect(page.locator("html")).toHaveAttribute("data-preview-microphone", "closed");
  await expect(composer(page)).toHaveValue("draft");
  await expect(notice(page)).toHaveCount(0);
  await page.waitForTimeout(500);
  expect(await page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads)).toBe(0);
});

test("a refused microphone is struck through and says how to allow it", async ({ page }) => {
  await open(page, "voice-mic-denied");
  await expect(state(page)).toHaveAttribute("data-voice-state", "denied");
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("data-voice-notice", "denied");
  await expect(modal(page).locator("[data-voice-notice]")).toHaveAttribute("role", "alert");
  await expect(modal(page).locator("[data-voice-again]")).toHaveText("try again");
});

test("on an insecure page the button is greyed and says why", async ({ page }) => {
  await open(page, "voice-insecure");
  await expect(state(page)).toHaveAttribute("data-voice-state", "unavailable-insecure");
  await expect(page.locator("[data-voice-button]")).toHaveAttribute("aria-disabled", "true");
  await expect(page.locator("[data-voice-button]")).toHaveClass(/(^|\s)opacity-40(\s|$)/);
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "insecure");
  await expect(modal(page)).toHaveCount(0);
});

test("with no provider the button leads to Settings › Voice input", async ({ page }) => {
  await open(page, "voice-no-provider");
  await expect(state(page)).toHaveAttribute("data-voice-state", "unavailable-no_provider");
  // Greyed, as wherever it cannot record.
  await expect(page.locator("[data-voice-button]")).toHaveClass(/(^|\s)opacity-40(\s|$)/);
  await expect(notice(page)).toHaveAttribute("data-voice-notice", "no_provider");
  await expect(modal(page)).toHaveCount(0);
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
  await expect(modal(page)).toHaveCount(0);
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
