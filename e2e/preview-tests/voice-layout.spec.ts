import { expect, test, type Page } from "@playwright/test";

// Voice input and the window's width, over the preview's synthetic microphone
// and its mock transcription route. The window crossing the phone breakpoint
// (768px) cancels voice input: `voice-resize-cancel.spec.ts`, both ways,
// while recording and while transcribing, wherever a composer is. Here, what
// is around that: a pane beside the routed view, which a phone does not
// show, cancelled with the rest and back with its draft; a window resized on
// one side of the breakpoint, which leaves a recording be; and the recording
// after a cancel, which goes in as any other.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";
const NOTICE = "The window size changed: voice input was cancelled.";
const WIDE = { width: 1440, height: 1000 };
const NARROWER = { width: 1000, height: 900 };
const NARROW = { width: 720, height: 1000 };
const DRAFT = "draft before the recording";
const WITH_TRANSCRIPT = new RegExp(`^${DRAFT} ?${TRANSCRIPT}$`);

const composer = (page: Page) => page.locator("[data-composer]").first();
const modal = (page: Page) => page.locator("[data-voice-dialog]");
const microphone = (page: Page) => page.locator("html");
/** The line that says why, in the composer the reader is in. */
const notice = (page: Page) => page.locator("[data-voice-cancelled]");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

async function open(page: Page, size: { width: number; height: number }): Promise<void> {
  await page.setViewportSize(size);
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  await expect(composer(page).locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function startRecording(page: Page, scope = composer(page)): Promise<void> {
  await scope.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await page.waitForTimeout(800);
}

test("a pane beside the routed view, narrowed while recording: cancelled with the rest, a line says why; widened again, the pane is back with its draft", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone shows the routed view alone: no split");
  await open(page, WIDE);
  await composer(page).locator("textarea").click();
  await page.keyboard.press("ControlOrMeta+d");
  const beside = page.locator('[data-pane-id]:not([data-pane-id="main"])');
  await beside.getByRole("button", { name: /^Session/ }).click();
  await beside.getByRole("button", { name: /Review compound index for order lookup queries/ }).click();
  await expect(beside.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await beside.locator("textarea").fill(DRAFT);
  await startRecording(page, beside);

  await page.setViewportSize(NARROW);
  await expect(notice(page)).toHaveText(NOTICE);
  await expect(modal(page)).toHaveCount(0);
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await expect(beside).toHaveCount(0);
  await page.waitForTimeout(1_000);
  expect(await uploads(page)).toBe(0);

  await page.setViewportSize(WIDE);
  await expect(beside.locator("textarea")).toHaveValue(DRAFT);
});

test("a window resized on one side of the breakpoint leaves the recording be: its transcript goes in, and no line", async ({ page, isMobile }) => {
  test.skip(isMobile, "a window resized is a desktop's");
  await open(page, WIDE);
  const field = composer(page).locator("textarea");
  await field.fill(DRAFT);
  await startRecording(page);
  await page.setViewportSize(NARROWER);
  await page.waitForTimeout(400);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await modal(page).locator("[data-voice-stop]").click();
  await expect(field).toHaveValue(WITH_TRANSCRIPT, { timeout: 10_000 });
  await expect(modal(page)).toHaveCount(0);
  expect(await uploads(page)).toBe(1);
  await expect(notice(page)).toHaveCount(0);
});

test("after a cancel by the window crossing the breakpoint, the next recording goes in as any other", async ({ page, isMobile }) => {
  test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
  await open(page, NARROW);
  await composer(page).locator("textarea").fill(DRAFT);
  await startRecording(page);
  await page.setViewportSize(WIDE);
  await expect(notice(page)).toHaveText(NOTICE);
  await expect(modal(page)).toHaveCount(0);
  // The line put away by its ×.
  await notice(page).getByRole("button", { name: "dismiss" }).click();
  await expect(notice(page)).toHaveCount(0);

  const field = composer(page).locator("textarea");
  await expect(field).toHaveValue(DRAFT);
  await startRecording(page);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(field).toHaveValue(WITH_TRANSCRIPT, { timeout: 10_000 });
  await expect(modal(page)).toHaveCount(0);
  expect(await uploads(page)).toBe(1);
  await expect(notice(page)).toHaveCount(0);
});
