import { expect, test } from "@playwright/test";

// Voice input and an input method (Chinese or Japanese) composing in the
// field. The recording modal takes the focus while it is open, so nothing is
// composed during a recording or a transcription; what a reader can do is
// press the microphone mid-composition. The press commits the composition,
// and the transcript goes in at the cursor after the committed text, without
// breaking into it. (A transcript that comes back mid-composition waits for
// it to end, and × drops one held so: `web/test/voice-ime.test.tsx` and
// `voice-ime-cancel-press.test.tsx`.) Over the preview's synthetic
// microphone and its mock transcription route (`voice-idle`, which answers
// after 0.9 s); the input method is Chromium's own, driven over the
// DevTools protocol, so this runs in Chromium only.

const TRANSCRIPT = "check why the login page answers 500 after the session expires";

test.skip(({ browserName }) => browserName !== "chromium", "an input method is driven over the Chromium DevTools protocol");

test("the microphone pressed mid-composition: the composition is committed, and the transcript goes in after it", async ({ page }) => {
  await page.goto("/?scenario=voice-idle&theme=light&lang=en&chrome=0");
  const composer = page.locator("textarea");
  const modal = page.locator("[data-voice-dialog]");
  await composer.fill("draft ");

  const cdp = await page.context().newCDPSession(page);
  await composer.focus();
  await composer.evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 6));
  await cdp.send("Input.imeSetComposition", { text: "変換", selectionStart: 2, selectionEnd: 2 });
  await expect(composer).toHaveValue("draft 変換");

  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(900);
  await modal.locator("[data-voice-stop]").click();
  await expect(composer).toHaveValue(`draft 変換${TRANSCRIPT}`);
  await expect(modal).toHaveCount(0);
  await expect(page.locator("[data-composer] [data-voice-state]")).toHaveAttribute("data-voice-state", "idle");
});
