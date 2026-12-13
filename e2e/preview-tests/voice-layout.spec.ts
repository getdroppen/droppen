import { expect, test, type Locator, type Page } from "@playwright/test";

// Voice input across the phone breakpoint (768px), over the preview's
// synthetic microphone and its mock transcription route (which holds each
// answer 2.5 s). A phone's layout is the same pane tree shown alone
// (`data-pane-solo` on the routed view's pane), so crossing the breakpoint
// builds nothing anew. While the recording modal is open the layout stays as
// it was; once it has closed the layout follows the window, and the field the
// reader sees is the very one recorded in: its text, the focus, and the cursor
// right after the transcript, so that a second recording goes in right after
// the first. Cancel and Esc leave the selection as it was. A draft the browser
// refuses to store changes nothing of that. On a session (`voice-idle`), on a
// screen of two sessions (`voice-split`) and on a new chat (`/chat/new`).

const TRANSCRIPT = "check why the login page answers 500 after the session expires";
const WIDE = { width: 1440, height: 1000 };
const NARROW = { width: 720, height: 1000 };
const DRAFT = "draft OLD suffix";
const ONCE = `draft ${TRANSCRIPT} suffix`;
const TWICE = `draft ${TRANSCRIPT} ${TRANSCRIPT} suffix`;

const PLACES = {
  session: { path: "/?scenario=voice-idle", scope: (page: Page) => page.locator("[data-composer]").first() },
  screen: { path: "/?scenario=voice-split", scope: (page: Page) => page.locator('[data-pane-id="pane-voice-checkout"]') },
  "new chat": { path: "/chat/new?scenario=voice-idle", scope: (page: Page) => page.locator("[data-composer]").first() },
} as const;

const modal = (page: Page) => page.locator("[data-voice-dialog]");
const microphone = (page: Page) => page.locator("html");
const uploads = (page: Page) => page.evaluate(() => (window as unknown as { __previewVoiceUploads: number }).__previewVoiceUploads);
/** The routed view shown alone: a phone's layout. */
const solo = (page: Page) => page.locator('[data-pane-id="main"][data-pane-solo]');

async function open(page: Page, path: string, size: { width: number; height: number }, scope: Locator): Promise<void> {
  await page.setViewportSize(size);
  await page.goto(`${path}&theme=light&lang=en&chrome=0`);
  await expect(scope.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

/** The draft with "OLD" selected, and the field as an element: the one the reader must still see at the end. */
async function draft(scope: Locator) {
  const field = scope.locator("textarea");
  await field.fill(DRAFT);
  await field.evaluate((area) => (area as HTMLTextAreaElement).setSelectionRange(6, 9));
  return (await field.elementHandle())!;
}

/** Record, crossing to `size` while `during` (or not at all), and stop. */
async function record(page: Page, scope: Locator, crossing?: { size: { width: number; height: number }; during: "recording" | "transcribing" }) {
  await scope.locator("[data-voice-ready] [data-voice-button]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(800);
  if (crossing?.during === "recording") {
    await page.setViewportSize(crossing.size);
    await page.waitForTimeout(300);
    await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
    await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "open");
  }
  await modal(page).locator("[data-voice-stop]").click();
  await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
  if (crossing?.during === "transcribing") {
    await page.setViewportSize(crossing.size);
    await page.waitForTimeout(300);
    await expect(modal(page)).toHaveAttribute("data-voice-state", "transcribing");
  }
  await expect(modal(page)).toHaveCount(0, { timeout: 10_000 });
}

/** What the reader sees in the end: this very field, focused, with `value` and the cursor (or selection) at `selection`. */
async function sees(field: Awaited<ReturnType<typeof draft>>, value: string, selection: [number, number]) {
  await expect
    .poll(() =>
      field.evaluate((area) => {
        const box = area as HTMLTextAreaElement;
        return {
          connected: box.isConnected,
          shown: box.getClientRects().length > 0,
          focused: document.activeElement === box,
          value: box.value,
          selection: [box.selectionStart, box.selectionEnd],
        };
      }),
    )
    .toEqual({ connected: true, shown: true, focused: true, value, selection });
}

for (const [place, { path, scope }] of Object.entries(PLACES)) {
  for (const from of ["wide", "narrow"] as const) {
    for (const during of ["recording", "transcribing"] as const) {
      test(`${place}: ${from === "wide" ? "narrowed" : "widened"} past the breakpoint while ${during}, the same field gets the transcript, the focus and the cursor; a second recording goes in after the first`, async ({ page, isMobile }) => {
        test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
        const [start, end] = from === "wide" ? [WIDE, NARROW] : [NARROW, WIDE];
        await open(page, path, start, scope(page));
        const field = await draft(scope(page));
        await record(page, scope(page), { size: end, during });
        // The layout followed the window once the modal had closed.
        await expect(solo(page)).toHaveCount(end === NARROW ? 1 : 0);
        await sees(field, ONCE, [`draft ${TRANSCRIPT}`.length, `draft ${TRANSCRIPT}`.length]);
        expect(await uploads(page)).toBe(1);

        // The field not touched: the next recording goes in right after the first.
        await record(page, scope(page));
        await sees(field, TWICE, [`draft ${TRANSCRIPT} ${TRANSCRIPT}`.length, `draft ${TRANSCRIPT} ${TRANSCRIPT}`.length]);
        expect(await uploads(page)).toBe(2);
      });
    }
  }
}

for (const [how, from, place] of [
  ["cancel", "wide", "session"],
  ["Esc", "narrow", "new chat"],
] as const) {
  test(`${place}: ${how} after crossing the breakpoint leaves the same field, focused, with the selection as it was`, async ({ page, isMobile }) => {
    test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
    const { path, scope } = PLACES[place];
    const [start, end] = from === "wide" ? [WIDE, NARROW] : [NARROW, WIDE];
    await open(page, path, start, scope(page));
    const field = await draft(scope(page));
    await scope(page).locator("[data-voice-ready] [data-voice-button]").click();
    await expect(modal(page)).toHaveAttribute("data-voice-state", "recording");
    await page.waitForTimeout(600);
    await page.setViewportSize(end);
    await page.waitForTimeout(300);
    if (how === "cancel") await modal(page).locator("[data-voice-discard]").click();
    else await page.keyboard.press("Escape");
    await expect(modal(page)).toHaveCount(0);
    await expect(microphone(page)).toHaveAttribute("data-preview-microphone", "closed");
    await expect(solo(page)).toHaveCount(end === NARROW ? 1 : 0);
    await sees(field, DRAFT, [6, 9]);
    expect(await uploads(page)).toBe(0);
  });
}

test("session: a draft the browser refuses to store loses nothing across the breakpoint", async ({ page, isMobile }) => {
  test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
  // Storage full the moment the transcript would be stored with the draft.
  await page.addInitScript((said) => {
    const setItem = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key: string, value: string) {
      if (value.includes(said)) throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
      return setItem.call(this, key, value);
    };
  }, TRANSCRIPT.slice(0, 30));
  const { path, scope } = PLACES.session;
  await open(page, path, NARROW, scope(page));
  const field = await draft(scope(page));
  await record(page, scope(page), { size: WIDE, during: "transcribing" });
  await expect(solo(page)).toHaveCount(0);
  await sees(field, ONCE, [`draft ${TRANSCRIPT}`.length, `draft ${TRANSCRIPT}`.length]);
});

test("a plain split, narrowed while transcribing: the routed view alone, the same field; widened, the other pane back as it was", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone shows the routed view alone: no split");
  const { path, scope } = PLACES.session;
  await open(page, path, WIDE, scope(page));
  await scope(page).locator("textarea").click();
  await page.keyboard.press("ControlOrMeta+d");
  const other = page.locator('[data-pane-id]:not([data-pane-id="main"])');
  await expect(other).toHaveCount(1);
  await expect(other).toBeVisible();
  const field = await draft(page.locator('[data-pane-id="main"] [data-composer]'));
  await record(page, page.locator('[data-pane-id="main"]'), { size: NARROW, during: "transcribing" });
  await expect(solo(page)).toHaveCount(1);
  await expect(other).toBeHidden();
  await sees(field, ONCE, [`draft ${TRANSCRIPT}`.length, `draft ${TRANSCRIPT}`.length]);

  await page.setViewportSize(WIDE);
  await expect(solo(page)).toHaveCount(0);
  await expect(other).toBeVisible();
  await sees(field, ONCE, [`draft ${TRANSCRIPT}`.length, `draft ${TRANSCRIPT}`.length]);
});

test("a pane beside the routed view, narrowed while recording: the recording goes on and lands there; the pane, hidden then, keeps it", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone shows the routed view alone: no split");
  const { path, scope } = PLACES.session;
  await open(page, path, WIDE, scope(page));
  await scope(page).locator("textarea").click();
  await page.keyboard.press("ControlOrMeta+d");
  const beside = page.locator('[data-pane-id]:not([data-pane-id="main"])');
  await beside.getByRole("button", { name: /^Session/ }).click();
  await beside.getByRole("button", { name: /Review compound index for order lookup queries/ }).click();
  await expect(beside.locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  const field = await draft(beside.locator("[data-composer]"));
  // The layout waits for the modal: the pane is not hidden under the recording.
  await record(page, beside, { size: NARROW, during: "recording" });
  expect(await field.evaluate((area) => (area as HTMLTextAreaElement).value)).toBe(ONCE);
  expect(await uploads(page)).toBe(1);
  await expect(solo(page)).toHaveCount(1);
  await expect(beside).toBeHidden();

  await page.setViewportSize(WIDE);
  await expect(beside).toBeVisible();
  expect(await field.evaluate((area) => area.isConnected && (area as HTMLTextAreaElement).value)).toBe(ONCE);
});
