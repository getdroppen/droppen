import { expect, test, type Page } from "@playwright/test";

// Voice input lost with the page: the page reloaded while a recording or a
// transcription was under way. Neither can be picked up again — the recording
// was in the page's memory, the transcription one request whose answer only
// that page would have read — so the reloaded page says so, in the cancel
// line at the top of the composer, and nothing is typed in. A transcript
// typed in before the reload leaves nothing to say. Over the preview's
// synthetic microphone and its mock transcription route (answered after
// 0.9 s), on a session (`voice-idle`).
//
// The preview keeps `sessionStorage` in the page's memory, which a reload
// empties; a tab keeps its own. So this runs on a test page that boots the
// preview with the tab's own (`web/test/playwright/voice-reload-preview.html`).
// Once booted it is at the app's address, and a reload there is served the
// same test page.

const PAGE = "/test/playwright/voice-reload-preview.html";
const RELOADED = "The page was reloaded: the recording or transcription under way was lost.";
const TRANSCRIPT = "check why the login page answers 500 after the session expires";

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const notice = (page: Page) => page.locator("[data-voice-cancelled]");
const field = (page: Page) => page.locator("[data-composer] textarea").first();

async function ready(page: Page): Promise<void> {
  await expect(page.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function open(page: Page): Promise<void> {
  // Loaded again at the app's address (a reload), it is this page again.
  await page.route(
    (url) => url.pathname !== PAGE,
    async (route) => {
      if (route.request().resourceType() !== "document") return route.fallback();
      const response = await route.fetch({ url: new URL(PAGE, route.request().url()).toString() });
      await route.fulfill({ response });
    },
  );
  await page.goto(`${PAGE}?scenario=voice-idle&theme=light&lang=en&chrome=0`);
  await ready(page);
  await expect(page).not.toHaveURL(new RegExp(PAGE));
}

async function reload(page: Page): Promise<void> {
  await page.reload();
  await ready(page);
}

for (const during of ["recording", "transcribing"] as const) {
  test(`reloaded while ${during}: the reloaded page says it was lost, and nothing is typed in`, async ({ page }) => {
    await open(page);
    await page.locator("[data-voice-ready] [data-voice-button]").click();
    await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
    await page.waitForTimeout(800);
    if (during === "transcribing") {
      await modal(page).locator("[data-voice-stop]").click();
      await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
    }
    await reload(page);
    await expect(notice(page)).toHaveText(RELOADED);
    await expect(notice(page)).toHaveAttribute("data-voice-cancelled", "reloaded");
    await expect(notice(page)).toHaveCount(1);
    await expect(modal(page)).toHaveCount(0);
    // Past the route's hold: an answer would have come back by now.
    await page.waitForTimeout(1_500);
    await expect(field(page)).not.toHaveValue(new RegExp(TRANSCRIPT));
    // Said once: the page after this one has nothing to say.
    await reload(page);
    await page.waitForTimeout(500);
    await expect(notice(page)).toHaveCount(0);
  });
}

test("a transcript typed in before the reload: the reloaded page says nothing", async ({ page }) => {
  await open(page);
  await page.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(800);
  await modal(page).locator("[data-voice-stop]").click();
  await expect(field(page)).toHaveValue(new RegExp(TRANSCRIPT));
  await reload(page);
  await page.waitForTimeout(500);
  await expect(notice(page)).toHaveCount(0);
});
