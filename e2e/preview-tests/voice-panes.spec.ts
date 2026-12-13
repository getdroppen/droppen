import { expect, test, type Page } from "@playwright/test";

// Voice input beside other panes: a screen with two sessions side by side
// (`voice-split`), and a plain split of the routed view, over the preview's
// synthetic microphone and its mock transcription route, which holds each
// answer 2.5 s. The recording modal covers the page while it is open, so a
// reader leaves a recording by the browser's Back and Forward, not by a click
// or a chord:
// - a screen switched away from stays mounted, hidden: a recording in it is
//   thrown away (the microphone let go, nothing sent), and so is a
//   transcription still on its way, which is not typed in on return;
// - the app's chords that change what is behind the modal (Ctrl+D and
//   Ctrl+Shift+D split a pane, Ctrl+Shift+O opens a new session, Ctrl+F the
//   session's search) do nothing while it is open, recording or
//   transcribing: the transcript goes into the field it was recorded for,
//   and once the modal has closed they work again;
// - a press outside the modal (over the other composer, or the sidebar) is
//   no move: the recording goes on and lands in its own composer.
// Another pane taken up while a recording goes on elsewhere is in
// `web/test/voice-pane-current.test.tsx`: with the modal open, a reader
// cannot take up another pane here.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";
const SCREEN = "/screens/scr-voice-split";

const pane = (page: Page, id: "checkout" | "search") => page.locator(`[data-pane-id="pane-voice-${id}"]`);
const composer = (page: Page, id: "checkout" | "search") => pane(page, id).locator("textarea");
/** The composer's button's state (the modal is portalled out of the pane). */
const state = (page: Page, id: "checkout" | "search") => pane(page, id).locator("[data-voice-state]");
const modal = (page: Page) => page.locator("[data-voice-dialog]");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

async function open(page: Page, path = "/"): Promise<void> {
  await page.goto(`${path}?scenario=voice-split&theme=light&lang=en&chrome=0`);
  await expect(page.locator("[data-voice-ready] [data-voice-button]").first()).toBeVisible();
}

async function startRecording(page: Page, scope = page.locator("body")): Promise<void> {
  await scope.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
}

async function stopRecording(page: Page): Promise<void> {
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
}

const at = (href: string) => new RegExp(`${href.replace(/[/.]/g, "\\$&")}(\\?|$)`);

/** Switch screens the way a reader does: from the rail. */
async function go(page: Page, href: string): Promise<void> {
  await page.locator(`a[href="${href}"]:visible`).first().click();
  await expect(page).toHaveURL(at(href));
}

/** The screen, with `/chat` one step forward in the history: Forward leaves the screen while the modal covers the rail. */
async function screenWithChatAhead(page: Page): Promise<void> {
  await open(page);
  await go(page, "/chat");
  await page.goBack();
  await expect(page).toHaveURL(at(SCREEN));
  await expect(pane(page, "checkout").locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
}

/** Ctrl+D: a new pane beside the current one, and the current one itself. */
async function splitCurrentPane(page: Page): Promise<void> {
  const before = await page.locator("[data-pane-id]").count();
  await page.keyboard.press("ControlOrMeta+d");
  await expect(page.locator("[data-pane-id]")).toHaveCount(before + 1);
}

/** The chords that change what is behind the modal: split, split below, a new session, the session's search. */
const VIEW_CHORDS = ["ControlOrMeta+d", "ControlOrMeta+Shift+d", "ControlOrMeta+Shift+o", "ControlOrMeta+f"];

/** Each of them pressed with the modal open: the panes, the address and the session's search as they were. */
async function viewChordsHeld(page: Page): Promise<void> {
  const panes = await page.locator("[data-pane-id]").count();
  const address = page.url();
  await expect(page.locator("[data-session-search-input]")).toHaveCount(0);
  for (const chord of VIEW_CHORDS) await page.keyboard.press(chord);
  await page.waitForTimeout(300);
  await expect(page.locator("[data-pane-id]")).toHaveCount(panes);
  expect(page.url()).toBe(address);
  await expect(page.locator("[data-session-search-input]")).toHaveCount(0);
}

/** A point on the backdrop: over `target` when the modal leaves it uncovered, else the page's top-left corner. */
async function pressBackdrop(page: Page, target: string): Promise<void> {
  const point = await page.evaluate((selector) => {
    const backdrop = document.querySelector("[data-voice-backdrop]");
    const box = document.querySelector(selector)?.getBoundingClientRect();
    const candidates = box ? [{ x: box.left + box.width / 2, y: box.top + box.height / 2 }] : [];
    candidates.push({ x: 8, y: 8 });
    return candidates.find(({ x, y }) => backdrop !== null && document.elementFromPoint(x, y) === backdrop) ?? null;
  }, target);
  expect(point, "a point on the backdrop").not.toBeNull();
  await page.mouse.click(point!.x, point!.y);
}

test("a screen switched away from while recording lets the microphone go and sends nothing", async ({ page }) => {
  await screenWithChatAhead(page);
  await composer(page, "checkout").fill("draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(800);

  await page.goForward();
  await expect(page).toHaveURL(at("/chat"));
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await expect(modal(page)).toHaveCount(0);
  await page.waitForTimeout(1_000);
  expect(await uploads(page)).toBe(0);

  await page.goBack();
  await expect(page).toHaveURL(at(SCREEN));
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "idle");
  await expect(composer(page, "checkout")).toHaveValue("draft");
  await expect(pane(page, "checkout").locator("[data-voice-notice]")).toHaveCount(0);
  expect(await uploads(page)).toBe(0);
});

test("the routed view covered by a screen while recording lets the microphone go and sends nothing", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone's bar has no screens to go to from a session");
  await open(page, "/sessions/codex/sess-search-index");
  await go(page, SCREEN);
  await page.goBack();
  const routed = page.locator("[data-composer]:visible");
  await expect(routed).toHaveCount(1);
  await startRecording(page, routed);
  await page.waitForTimeout(800);

  await page.goForward();
  await expect(page).toHaveURL(at(SCREEN));
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
  await page.waitForTimeout(1_000);
  expect(await uploads(page)).toBe(0);
});

test("a transcription on its way when its screen is switched away from is not typed in on return", async ({ page }) => {
  await screenWithChatAhead(page);
  await composer(page, "checkout").fill("draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(900);
  await stopRecording(page);
  expect(await uploads(page)).toBe(1);

  await page.goForward();
  await expect(modal(page)).toHaveCount(0);
  // Past the route's 2.5 s hold: the answer has come back (or would have).
  await page.waitForTimeout(3_000);
  await page.goBack();
  await expect(page).toHaveURL(at(SCREEN));
  await expect(state(page, "checkout")).toHaveAttribute("data-voice-state", "idle");
  await page.waitForTimeout(300);
  await expect(composer(page, "checkout")).toHaveValue("draft");
});

test("a press over the other composer while transcribing is no move: the transcript goes into its own composer", async ({ page }) => {
  await open(page);
  await composer(page, "checkout").fill("draft a");
  await composer(page, "search").fill("new draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(900);
  await stopRecording(page);

  await pressBackdrop(page, '[data-pane-id="pane-voice-search"] textarea');
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");

  await expect(composer(page, "checkout")).toHaveValue(`draft a ${TRANSCRIPT}`);
  await expect(modal(page)).toHaveCount(0);
  await expect(composer(page, "search")).toHaveValue("new draft");
  await expect(composer(page, "search")).not.toBeFocused();
  // Back in its own field, after the transcript, on a phone too.
  await expect(composer(page, "checkout")).toBeFocused();
});

test("a plain split: with the modal open no chord changes the panes, and the transcript goes into its own field", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone shows the routed view alone: no split");
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  await expect(page.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await page.locator("textarea").first().click();
  await page.keyboard.press("ControlOrMeta+d");
  const left = page.locator("[data-pane-id]").nth(0);
  const right = page.locator("[data-pane-id]").nth(1);
  await right.getByRole("button", { name: /^Session/ }).click();
  await right.getByRole("button", { name: /Review compound index for order lookup queries/ }).click();
  await expect(right.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  const field = left.locator("textarea");
  await field.fill("draft");
  const recordedFor = await field.elementHandle();

  await startRecording(page, left);
  await page.waitForTimeout(700);
  await viewChordsHeld(page);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await stopRecording(page);
  await viewChordsHeld(page);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");

  // Into the very field it was recorded for, not one built anew.
  await expect(field).toHaveValue(`draft ${TRANSCRIPT}`);
  expect(await recordedFor!.evaluate((area) => area.isConnected && (area as HTMLTextAreaElement).value)).toBe(`draft ${TRANSCRIPT}`);
  await expect(modal(page)).toHaveCount(0);
  expect(await uploads(page)).toBe(1);
  // Closed: the chords work again.
  await expect(field).toBeFocused();
  await splitCurrentPane(page);
});

test("a keep-alive screen: with the modal open no chord changes the panes, and the transcript goes into its own field", async ({ page, isMobile }) => {
  test.skip(isMobile, "Ctrl+D splits a pane on a desktop");
  await open(page);
  await composer(page, "checkout").fill("draft");
  const recordedFor = await composer(page, "checkout").elementHandle();
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(700);
  await viewChordsHeld(page);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await stopRecording(page);
  await viewChordsHeld(page);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");

  await expect(composer(page, "checkout")).toHaveValue(`draft ${TRANSCRIPT}`);
  expect(await recordedFor!.evaluate((area) => area.isConnected && (area as HTMLTextAreaElement).value)).toBe(`draft ${TRANSCRIPT}`);
  await expect(modal(page)).toHaveCount(0);
  expect(await uploads(page)).toBe(1);
  await expect(composer(page, "checkout")).toBeFocused();
  await splitCurrentPane(page);
});

test("a press over the sidebar is no move: the recording goes on, and then into its own composer", async ({ page }) => {
  await open(page);
  await composer(page, "checkout").fill("draft");
  await startRecording(page, pane(page, "checkout"));
  await page.waitForTimeout(500);
  await pressBackdrop(page, "nav");
  await page.waitForTimeout(700);
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  await stopRecording(page);
  await expect(composer(page, "checkout")).toHaveValue(`draft ${TRANSCRIPT}`);
  expect(await uploads(page)).toBe(1);
});
