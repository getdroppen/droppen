import { expect, test } from "@playwright/test";

// A transcript that comes back while the reader is composing with an input
// method (Chinese or Japanese) waits for the composition to end, then goes
// in at the cursor after the committed text; it does not break into the
// words being composed. Over the preview's synthetic microphone and its mock
// transcription route (`voice-idle`, which answers after 0.9 s); the input
// method is Chromium's own, driven over the DevTools protocol, so this runs
// in Chromium only. × clicked mid-composition throws a held transcript away;
// a right press on it does not.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";

test.skip(({ browserName }) => browserName !== "chromium", "an input method is driven over the Chromium DevTools protocol");

test("a transcript that comes back mid-composition goes in after the committed text", async ({ page }) => {
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  const composer = page.locator("textarea");
  const state = page.locator("[data-voice-state]");
  await composer.fill("draft ");

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(state).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(900);
  await page.locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  // Composing in the field while the answer is on its way.
  const cdp = await page.context().newCDPSession(page);
  await composer.focus();
  await composer.evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 6));
  await cdp.send("Input.imeSetComposition", { text: "へんかん", selectionStart: 4, selectionEnd: 4 });
  await expect(composer).toHaveValue("draft へんかん");
  // The answer has come back (0.9 s): held, still shown as transcribing.
  await page.waitForTimeout(1_800);
  await expect(composer).toHaveValue("draft へんかん");
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  // Committed: then the transcript goes in after it.
  await cdp.send("Input.insertText", { text: "変換" });
  await expect(composer).toHaveValue(`draft 変換${TRANSCRIPT}`);
  await expect(state).toHaveAttribute("data-voice-state", "idle");
});

test("× clicked mid-composition, with the transcript held: the composition stays, the transcript does not go in", async ({ page }) => {
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  const composer = page.locator("textarea");
  const state = page.locator("[data-voice-state]");
  await composer.fill("draft ");

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(state).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(900);
  await page.locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  const cdp = await page.context().newCDPSession(page);
  await composer.focus();
  await composer.evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 6));
  await cdp.send("Input.imeSetComposition", { text: "へんかん", selectionStart: 4, selectionEnd: 4 });
  // The answer has come back (0.9 s) and is held for the composition.
  await page.waitForTimeout(1_800);
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  // A real click: the press ends the composition and takes the focus before any click would come.
  await page.locator("[data-voice-cancel]").click();
  await page.waitForTimeout(500);
  await expect(composer).toHaveValue("draft へんかん");
  await expect(state).toHaveAttribute("data-voice-state", "idle");
});

test("× pressed with the right button mid-composition, with the transcript held: nothing is cancelled, the transcript goes in after the composition", async ({ page }) => {
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  const composer = page.locator("textarea");
  const state = page.locator("[data-voice-state]");
  await composer.fill("draft ");

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(state).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(900);
  await page.locator('[data-voice-state="recording"] [data-voice-button]').click();
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  const cdp = await page.context().newCDPSession(page);
  await composer.focus();
  await composer.evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 6));
  await cdp.send("Input.imeSetComposition", { text: "へんかん", selectionStart: 4, selectionEnd: 4 });
  await page.waitForTimeout(1_800);
  await expect(state).toHaveAttribute("data-voice-state", "transcribing");

  // A right press ends the composition and opens the menu: no click, no cancel.
  await page.locator("[data-voice-cancel]").click({ button: "right" });
  await expect(composer).toHaveValue(`draft へんかん${TRANSCRIPT}`);
  await expect(state).toHaveAttribute("data-voice-state", "idle");
});
