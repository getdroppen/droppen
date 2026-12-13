import { expect, test, type Locator, type Page } from "@playwright/test";

// Voice input across the phone breakpoint (768px), over the preview's
// synthetic microphone and its mock transcription route. The layout on the
// other side of the breakpoint is built anew, composers and all, so the
// window crossing it while recording or transcribing cancels voice input:
// the microphone let go and nothing sent; a transcription's request aborted
// and its answer never typed in; a line says why; the draft as it was. Both
// ways, while recording and while transcribing, on a session (`voice-idle`),
// on it split beside another pane, on a screen of two sessions
// (`voice-split`) and on a new chat (`/chat/new`).
//
// A new chat's text lives only in its page, which the layout builds anew on
// the other side of the breakpoint: a draft typed there is lost by the
// crossing itself, voice input or not, as it was before voice input. There
// only the transcript not going in is checked.

const NOTICE = "The window size changed: voice input was cancelled.";
const WIDE = { width: 1440, height: 1000 };
const NARROW = { width: 720, height: 1000 };
type Size = typeof WIDE;
const DRAFT = "draft before the recording";

interface Place {
  path: string;
  /** The composer recorded in, at `size`. */
  scope: (page: Page, size: Size) => Locator;
  /** Made ready, wide, before the window takes its starting size. */
  prepare?: (page: Page) => Promise<void>;
  /** The draft outlives the layout built anew: a session's is stored, a new chat's is not. */
  keepsDraft: boolean;
}

const composer = (page: Page) => page.locator("[data-composer]").first();
const PLACES: Record<string, Place> = {
  session: { path: "/?scenario=voice-idle", scope: composer, keepsDraft: true },
  split: {
    path: "/?scenario=voice-idle",
    // A phone shows the routed view alone.
    scope: (page, size) => (size === WIDE ? page.locator('[data-pane-id="main"] [data-composer]') : composer(page)),
    prepare: async (page) => {
      await composer(page).locator("textarea").click();
      await page.keyboard.press("ControlOrMeta+d");
      await expect(page.locator('[data-pane-id]:not([data-pane-id="main"])')).toHaveCount(1);
    },
    keepsDraft: true,
  },
  screen: { path: "/?scenario=voice-split", scope: (page) => page.locator('[data-pane-id="pane-voice-checkout"]'), keepsDraft: true },
  "new chat": { path: "/chat/new?scenario=voice-idle", scope: composer, keepsDraft: false },
};

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const microphone = (page: Page) => page.locator("html");
/** The line that says why, in the composer the reader is in. */
const notice = (page: Page) => page.locator("[data-voice-cancelled]");
/** Recordings the mock route received, and those of them whose request was aborted before it answered. */
const counts = (page: Page) =>
  page.evaluate(() => {
    const preview = window as unknown as { __previewVoiceUploads: number; __previewVoiceAborted: number };
    return { sent: preview.__previewVoiceUploads, aborted: preview.__previewVoiceAborted };
  });

const ready = (scope: Locator) => expect(scope.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();

async function open(page: Page, place: Place, size: Size): Promise<void> {
  const first = place.prepare ? WIDE : size;
  await page.setViewportSize(first);
  await page.goto(`${place.path}&theme=light&lang=en&chrome=0`);
  await ready(place.scope(page, first));
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
  if (!place.prepare) return;
  await place.prepare(page);
  await page.setViewportSize(size);
  // The layout on that side built before its composer is used: a phone's has
  // no panes. Until then the composer found may be the one going.
  if (size === NARROW) await expect(page.locator("[data-pane-id]")).toHaveCount(0);
  await ready(place.scope(page, size));
}

for (const [name, place] of Object.entries(PLACES)) {
  for (const from of ["wide", "narrow"] as const) {
    for (const during of ["recording", "transcribing"] as const) {
      test(`${name}: ${from === "wide" ? "narrowed" : "widened"} past the breakpoint while ${during}, voice input is cancelled, nothing typed in, and a line says why`, async ({ page, isMobile }) => {
        test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
        const [start, end] = from === "wide" ? [WIDE, NARROW] : [NARROW, WIDE];
        await open(page, place, start);
        await place.scope(page, start).locator("textarea").fill(DRAFT);
        await place.scope(page, start).locator("[data-voice-ready] [data-voice-button]").click();
        await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
        await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
        await page.waitForTimeout(800);
        if (during === "transcribing") {
          await modal(page).locator("[data-voice-stop]").click();
          await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
          // On its way: the route has it and holds its answer.
          await page.waitForFunction(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads === 1, null, { polling: "raf" });
        }

        await page.setViewportSize(end);
        await expect(notice(page)).toHaveText(NOTICE);
        await expect(modal(page)).toHaveCount(0);
        await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
        // Past the route's hold: an answer would have come back by now.
        await page.waitForTimeout(3_000);
        expect(await counts(page)).toEqual(during === "recording" ? { sent: 0, aborted: 0 } : { sent: 1, aborted: 1 });
        const field = place.scope(page, end).locator("textarea");
        await expect(field).toBeVisible();
        if (place.keepsDraft) await expect(field).toHaveValue(DRAFT);
        else await expect(field).not.toHaveValue(/login page/);
      });
    }
  }
}
