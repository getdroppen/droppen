import { expect, test, type Page } from "@playwright/test";

// Voice input on a screen with two sessions side by side (`voice-split`),
// over the preview's synthetic microphone and its mock transcription route,
// which holds each answer 2.5 s:
// - a screen switched away from stays mounted, hidden: a recording in it is
//   thrown away (the microphone let go, nothing sent), and so is a
//   transcription still on its way, which is not typed in on return;
// - a transcript goes only into the composer it was recorded in: moved to
//   the other one meanwhile, with its text selected, that one keeps its
//   text, selection and focus.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";
const SCREEN = "/screens/scr-voice-split";

const pane = (page: Page, id: "checkout" | "search") => page.locator(`[data-pane-id="pane-voice-${id}"]`);
const composer = (page: Page, id: "checkout" | "search") => pane(page, id).locator("textarea");
const state = (page: Page, id: "checkout" | "search") => pane(page, id).locator("[data-voice-state]");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

async function open(page: Page, path = "/"): Promise<void> {
  await page.goto(`${path}?scenario=voice-split&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-ready] [data-voice-button]").first()).toBeVisible();
}

async function startRecording(page: Page, scope = page.locator("body")): Promise<void> {
  await scope.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(scope.locator("[data-voice-state]")).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
}

const at = (href: string) => new RegExp(`${href.replace(/[/.]/g, "\\$&")}(\\?|$)`);

/** Switch screens the way a reader does: from the rail. */
async function go(page: Page, href: string): Promise<void> {
  await page.locator(`a[href="${href}"]:visible`).first().click();
  await expect(page).toHaveURL(at(href));
}

/** Back to the screen, as on a phone, whose bar has no screens: the browser's Back. */
async function backToScreen(page: Page): Promise<void> {
  await page.goBack();
  await expect(page).toHaveURL(at(SCREEN));
}

test("a screen switched away from while recording lets the microphone go and sends nothing", async ({ page }) => {
  await open(page);
  await composer(page, "checkout").fill("draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(800);

  await go(page, "/chat");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await page.waitForTimeout(1_000);
  expect(await uploads(page)).toBe(0);

  await backToScreen(page);
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "idle");
  await expect(composer(page, "checkout")).toHaveValue("draft");
  await expect(pane(page, "checkout").locator("[data-voice-notice]")).toHaveCount(0);
  expect(await uploads(page)).toBe(0);
});

test("the routed view covered by a screen while recording lets the microphone go and sends nothing", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone's bar has no screens to go to from a session");
  await open(page, "/sessions/codex/sess-search-index");
  const routed = page.locator("[data-composer]:visible");
  await expect(routed).toHaveCount(1);
  await startRecording(page, routed);
  await page.waitForTimeout(800);

  await go(page, SCREEN);
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await page.waitForTimeout(1_000);
  expect(await uploads(page)).toBe(0);
});

test("a transcription on its way when its screen is switched away from is not typed in on return", async ({ page }) => {
  await open(page);
  await composer(page, "checkout").fill("draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(900);
  await pane(page, "checkout").locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "transcribing");
  expect(await uploads(page)).toBe(1);

  await go(page, "/chat");
  // Past the route's 2.5 s hold: the answer has come back (or would have).
  await page.waitForTimeout(3_000);
  await backToScreen(page);
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "idle");
  await page.waitForTimeout(300);
  await expect(composer(page, "checkout")).toHaveValue("draft");
});

test("a transcript goes into the composer it was recorded in, not the one the reader moved to", async ({ page }) => {
  await open(page);
  await composer(page, "checkout").fill("draft a");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(900);
  await pane(page, "checkout").locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "transcribing");

  // To the other session's composer, its text all selected, as the answer is on its way.
  const other = composer(page, "search");
  await other.fill("new draft");
  await other.selectText();
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "transcribing");

  await expect(composer(page, "checkout")).toHaveValue(`draft a ${TRANSCRIPT}`);
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "idle");
  await expect(other).toHaveValue("new draft");
  await expect(other).toBeFocused();
  expect(await other.evaluate((area) => [(area as HTMLTextAreaElement).selectionStart, (area as HTMLTextAreaElement).selectionEnd])).toEqual([0, 9]);
  // Typing on goes where the reader is: over the selection in the other composer.
  await page.keyboard.type("typed");
  await expect(other).toHaveValue("typed");
  await expect(composer(page, "checkout")).toHaveValue(`draft a ${TRANSCRIPT}`);
});
