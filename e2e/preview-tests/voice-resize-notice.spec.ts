import { expect, test, type Page } from "@playwright/test";
import { steadyBoxes } from "./voice-boxes";

// The line that says voice input was cancelled by the window crossing the
// phone breakpoint (768px), over the preview's synthetic microphone: at the
// top of the composer's box, in room of its own. While it is shown nothing of
// the draft is under it: every point along the draft's first line is the
// field's, and a press there puts the cursor where it was pressed. Read out,
// in each of the four languages, from the page's one status region: outside
// every composer, there before the crossing and kept across it, its words put
// in once. The line itself is no live region.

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
const REGION = "[data-voice-cancelled-announce]";

/** Keep the page's region on the page, and each time words are put in it. */
async function watchRegion(page: Page): Promise<void> {
  await page.evaluate((selector) => {
    const region = document.querySelector(selector);
    if (!region) throw new Error("no region before the crossing");
    const kept = window as unknown as { __region: Element; __put: string[] };
    kept.__region = region;
    kept.__put = [];
    new MutationObserver((records) => {
      for (const record of records) {
        if (record.type === "characterData") kept.__put.push(record.target.textContent ?? "");
        for (const node of record.addedNodes) kept.__put.push(node.textContent ?? "");
      }
    }).observe(region, { childList: true, characterData: true, subtree: true });
  }, REGION);
}

/** The region now, against the one kept before the crossing. */
const region = (page: Page) =>
  page.evaluate((selector) => {
    const kept = window as unknown as { __region: Element; __put: string[] };
    return {
      same: document.querySelector(selector) === kept.__region && kept.__region.isConnected,
      inComposer: !!kept.__region.closest("[data-composer]"),
      role: kept.__region.getAttribute("role"),
      live: kept.__region.getAttribute("aria-live"),
      put: kept.__put,
    };
  }, REGION);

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
  await watchRegion(page);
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

    const [box, line] = await steadyBoxes(page, ["[data-composer] textarea", "[data-voice-cancelled]"]);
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
  test(`${lang}: the line is read out once, in the page's language, from the page's region kept across the crossing`, async ({ page, isMobile }) => {
    test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
    await cancelByCrossing(page, WIDE, NARROW, lang);
    const after = { same: true, inComposer: false, role: "status", live: "polite", put: [SAID[lang]] };
    await expect.poll(() => region(page)).toEqual(after);
    await page.waitForTimeout(500);
    expect(await region(page), "put in once").toEqual(after);
    // Once, while the line is shown: a check that waits would pass as it goes.
    await expect(notice(page)).toBeVisible();
    const inLiveRegion = await notice(page).evaluate((line) => !!line.closest("[role=status], [role=alert], [role=log], [aria-live]"));
    expect(inLiveRegion, "the line itself no live region: not read twice").toBe(false);
  });
}
