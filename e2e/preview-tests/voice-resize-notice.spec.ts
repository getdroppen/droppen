import { expect, test, type Page } from "@playwright/test";

// The line that says voice input was cancelled by the window crossing the
// phone breakpoint (768px), over the preview's synthetic microphone: at the
// top of the composer's box, in room of its own. While it is shown nothing of
// the draft is under it: every point along the draft's first line is the
// field's, and a press there puts the cursor where it was pressed. Read out
// (a status region), in each of the four languages.

const WIDE = { width: 1440, height: 900 };
const EDGE = { width: 767, height: 900 };
const NARROW = { width: 720, height: 900 };
const DRAFT = "check the retry budget on the checkout service";
const SAID = {
  en: "The window size changed: voice input was cancelled.",
  "zh-CN": "窗口大小变了，语音输入已取消。",
  "zh-TW": "視窗大小變了，語音輸入已取消。",
  ja: "ウィンドウのサイズが変わったため、音声入力をキャンセルしました。",
} as const;

const composer = (page: Page) => page.locator("[data-composer]").first();
const field = (page: Page) => composer(page).locator("textarea");
const notice = (page: Page) => page.locator("[data-voice-cancelled]");

/** Record in a session's composer with `DRAFT` in it, and cross from `start` to `end` while recording. */
async function cancelByCrossing(page: Page, start: typeof WIDE, end: typeof WIDE, lang: keyof typeof SAID = "en"): Promise<void> {
  await page.setViewportSize(start);
  await page.goto(`/?scenario=voice-idle&theme=light&lang=${lang}&chrome=0`);
  await expect(composer(page).locator("[data-voice-ready] [data-voice-button]")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
  await field(page).fill(DRAFT);
  await composer(page).locator("[data-voice-ready] [data-voice-button]").click();
  await expect(page.locator("[data-voice-dialog]")).toHaveAttribute("data-voice-state", "recording");
  await page.waitForTimeout(800);
  await page.setViewportSize(end);
  await expect(notice(page)).toHaveText(SAID[lang]);
  await expect(page.locator("[data-voice-dialog]")).toHaveCount(0);
}

for (const [way, start, end] of [
  ["narrowed", WIDE, EDGE],
  ["widened", NARROW, WIDE],
] as const) {
  test(`${way} past the breakpoint: the line is above the draft, and a press on the draft's first line puts the cursor there while it is shown`, async ({ page, isMobile }) => {
    test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
    await cancelByCrossing(page, start, end);
    await expect(field(page)).toHaveValue(DRAFT);
    await expect(field(page)).not.toBeFocused();

    const box = (await field(page).boundingBox())!;
    const line = (await notice(page).boundingBox())!;
    expect.soft(line.y + line.height, "above the field, not over it").toBeLessThanOrEqual(box.y + 0.5);
    // Where the first line of text is, by the field's own padding, line height and font.
    const metrics = await field(page).evaluate((area, text) => {
      const style = getComputedStyle(area);
      const pen = document.createElement("canvas").getContext("2d")!;
      pen.font = style.font;
      return { top: parseFloat(style.paddingTop), left: parseFloat(style.paddingLeft), right: parseFloat(style.paddingRight), height: parseFloat(style.lineHeight), text: pen.measureText(text).width };
    }, DRAFT);
    const y = box.y + metrics.top + metrics.height / 2;
    const [lineStart, inWords, pastEnd] = [box.x + metrics.left + 1, box.x + metrics.left + metrics.text / 2, box.x + box.width - metrics.right - 2];
    for (const x of [lineStart, inWords, pastEnd]) {
      expect.soft(await page.evaluate(([px, py]) => document.elementFromPoint(px, py)?.tagName, [x, y]), `the field at (${Math.round(x)}, ${Math.round(y)})`).toBe("TEXTAREA");
    }

    // In the middle of the draft's words, at the start of the line, past its end: the cursor goes there each time.
    const cursor = () => field(page).evaluate((area) => [(area as HTMLTextAreaElement).selectionStart, (area as HTMLTextAreaElement).selectionEnd]);
    await page.mouse.click(inWords, y);
    await expect(field(page)).toBeFocused();
    const [at, to] = await cursor();
    expect(at, "within the words").toBe(to);
    expect(at).toBeGreaterThan(DRAFT.length / 4);
    expect(at).toBeLessThan((DRAFT.length * 3) / 4);
    await page.mouse.click(lineStart, y);
    expect(await cursor()).toEqual([0, 0]);
    await page.mouse.click(pastEnd, y);
    expect(await cursor()).toEqual([DRAFT.length, DRAFT.length]);
    await expect(notice(page), "still shown").toBeVisible();
    await expect(field(page)).toHaveValue(DRAFT);
  });
}

for (const lang of ["en", "zh-CN", "zh-TW", "ja"] as const) {
  test(`${lang}: the line is read out, in the page's language`, async ({ page, isMobile }) => {
    test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
    await cancelByCrossing(page, WIDE, NARROW, lang);
    await expect(notice(page).locator("xpath=..")).toHaveAttribute("role", "status");
  });
}
