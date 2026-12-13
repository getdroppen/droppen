import { expect, test, type Page } from "@playwright/test";

// Voice input across the phone breakpoint (768px), over the preview's
// synthetic microphone and its mock transcription route (which holds each
// answer 2.5 s). The layout on the other side of it builds the routed view
// anew, composer and all. While the recording modal is open the layout stays
// as it was: the window resized past the breakpoint, either way, while
// recording or while transcribing, the recording goes on and its transcript
// goes into the very field it was recorded for, sent once. Once the modal has
// closed the layout follows the window, and the field built anew holds the
// same text. On a session (`voice-idle`) and on a screen of two sessions
// (`voice-split`).

const TRANSCRIPT = "check why the login page answers 500 after the session expires";
const WIDE = { width: 1440, height: 1000 };
const NARROW = { width: 720, height: 1000 };

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);

for (const scenario of ["voice-idle", "voice-split"] as const) {
  /** The composer recorded in: the session's own, or the screen's checkout pane's. */
  const scope = (page: Page) => (scenario === "voice-idle" ? page.locator("[data-composer]").first() : page.locator('[data-pane-id="pane-voice-checkout"]'));
  for (const from of ["wide", "narrow"] as const) {
    for (const during of ["recording", "transcribing"] as const) {
      test(`${scenario}: ${from === "wide" ? "narrowed" : "widened"} past the breakpoint while ${during}, the transcript goes into its own field, then the layout follows`, async ({ page, isMobile }) => {
        test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
        const [start, end] = from === "wide" ? [WIDE, NARROW] : [NARROW, WIDE];
        await page.setViewportSize(start);
        await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
        await expect(scope(page).locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
        await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
        const field = scope(page).locator("textarea");
        await field.fill("draft");
        const recordedFor = (await field.elementHandle())!;
        const connected = () => recordedFor.evaluate((area) => area.isConnected);

        await scope(page).locator("[data-voice-ready] [data-voice-button]").click();
        await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
        await page.waitForTimeout(900);
        if (during === "recording") {
          await page.setViewportSize(end);
          await page.waitForTimeout(400);
          await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
          await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
          expect(await connected(), "the field kept while the modal is open").toBe(true);
        }
        await modal(page).locator("[data-voice-stop]").click();
        await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
        if (during === "transcribing") {
          await page.setViewportSize(end);
          await page.waitForTimeout(400);
          await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
          expect(await connected(), "the field kept while the modal is open").toBe(true);
        }

        // Into the very field it was recorded for.
        await expect.poll(() => recordedFor.evaluate((area) => (area as HTMLTextAreaElement).value)).toBe(`draft ${TRANSCRIPT}`);
        await expect(modal(page)).toHaveCount(0);
        expect(await uploads(page)).toBe(1);
        // Then the layout follows the window: the field is built anew, with the same text.
        await expect.poll(connected).toBe(false);
        await expect(scope(page).locator("textarea")).toHaveValue(`draft ${TRANSCRIPT}`);
        if (scenario === "voice-idle") {
          if (end === NARROW) await expect(page.locator("[data-pane-id]")).toHaveCount(0);
          else await expect(page.locator("[data-pane-id]")).not.toHaveCount(0);
        }
        await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
      });
    }
  }
}
