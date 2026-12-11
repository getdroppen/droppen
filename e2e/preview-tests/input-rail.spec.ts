import { expect, test, type Page } from "@playwright/test";

// The rail of a session's inputs, rendered for real: the gutter beside the
// transcript on a desktop, the header button and its bottom sheet on a phone,
// and the window alone where the server cannot list the inputs. Synthetic
// sessions from `web/test/playwright/input-rail-fixture.ts`.
//
// Nothing here may mark anything read: every write the page makes is
// recorded, and none may come from the rail or the sheet. Opening a session
// says it was seen on its own (`useReportSeen`), so the count is taken once
// that settles and compared after.

const SHOT_DIR = process.env.RAIL_SHOT_DIR ?? "";

const PERSON = "/sessions/claude/sess-rail-person";
const PEER = "/sessions/acp/sess-rail-peer";
const MIXED = "/sessions/claude/sess-rail-mixed";
const MANY = "/sessions/claude/sess-rail-many";

interface RailMetrics {
  writes: string[];
  inputs: string[];
  history: string[];
}

async function open(page: Page, route: string, extra = ""): Promise<void> {
  await page.goto(`/test/playwright/input-rail-preview.html?lang=zh-CN&route=${encodeURIComponent(route)}${extra}`);
  await expect(page.locator(".transcript-scroll")).toBeVisible();
}

async function metrics(page: Page): Promise<RailMetrics> {
  return page.evaluate(() => (window as unknown as { __railMetrics: RailMetrics }).__railMetrics);
}

/** The writes once the page has stopped making them on its own. */
async function settledWrites(page: Page): Promise<number> {
  let last = -1;
  for (let round = 0; round < 20; round++) {
    const now = (await metrics(page)).writes.length;
    if (now === last) return now;
    last = now;
    await page.waitForTimeout(400);
  }
  return last;
}

async function maybeShot(page: Page, name: string): Promise<void> {
  if (!SHOT_DIR) return;
  await page.screenshot({ path: `${SHOT_DIR}/${name}.png` });
}

/** Whether the transcript row for `index` is in the scroller's sight. */
async function rowInSight(page: Page, index: number): Promise<boolean> {
  return page.evaluate((at) => {
    const scroller = document.querySelector<HTMLElement>(".transcript-scroll");
    const row = scroller?.querySelector<HTMLElement>(`[data-ti="${at}"]`);
    if (!scroller || !row) return false;
    const s = scroller.getBoundingClientRect();
    const r = row.getBoundingClientRect();
    return r.bottom > s.top + 1 && r.top < s.bottom - 1;
  }, index);
}

const readyDots = (page: Page) => page.locator("nav[data-input-rail] [data-input-dot]:not([aria-disabled])");

test.describe("desktop: the rail beside the transcript", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium", "the rail is drawn on a pane at least 480px wide");
  });

  test("one dot per prompt in a 16px gutter, the newest current, a card on hover, a jump out of the window that writes nothing", async ({ page }, testInfo) => {
    await open(page, PERSON);
    await expect(readyDots(page)).toHaveCount(60);
    const dots = page.locator("[data-input-dot]");
    await expect(dots.last()).toHaveAttribute("aria-current", "true");

    // A gutter of its own, left of the transcript: never over it.
    const rail = await page.locator("nav[data-input-rail]").boundingBox();
    const scroller = await page.locator(".transcript-scroll").boundingBox();
    expect(rail && scroller).toBeTruthy();
    expect(rail!.width).toBe(16);
    expect(rail!.x + rail!.width).toBeLessThanOrEqual(scroller!.x + 0.5);

    const writes = await settledWrites(page);
    const asked = (await metrics(page)).inputs.length;

    await dots.nth(20).hover();
    const card = page.locator("[data-input-card]");
    await expect(card).toBeVisible();
    await expect(card).toContainText("Revert the last change to the stop-word list");
    await expect(card).toContainText("第 21 条，共 60 条");
    await maybeShot(page, `${testInfo.project.name}-card`);

    // The first prompt is far above the window the view opened with.
    expect(await rowInSight(page, 0)).toBe(false);
    const histories = (await metrics(page)).history.length;
    await dots.first().click();
    await expect.poll(() => rowInSight(page, 0)).toBe(true);
    await expect(dots.first()).toHaveAttribute("aria-current", "true");
    const after = await metrics(page);
    expect(after.history.length, "one window fetched for the jump").toBeGreaterThan(histories);
    expect(after.history.at(-1)).toContain("before=");

    // Reading on asks for nothing: the index is never fetched from a scroll.
    await page.mouse.move(900, 500);
    await page.mouse.wheel(0, 1600);
    await page.waitForTimeout(600);
    await page.mouse.wheel(0, 1600);
    await page.waitForTimeout(600);
    const end = await metrics(page);
    expect(end.inputs.length, `no index fetched by the jump or the scroll (${JSON.stringify(end.inputs)})`).toBe(asked);
    expect(end.writes.length, `nothing written (${JSON.stringify(end.writes)})`).toBe(writes);
  });

  test("a session another session drives: hollow rings and no receipt; a mixed one switches inside the list", async ({ page }) => {
    await open(page, PEER);
    await expect(page.locator('nav[data-input-rail="peer"] [data-input-dot]:not([aria-disabled])')).toHaveCount(14);
    const ring = await page.locator('nav[data-input-rail="peer"] [data-input-dot] [data-shape="dot"]').first().evaluate((el) => {
      const style = getComputedStyle(el);
      return { shadow: style.boxShadow, background: style.backgroundColor };
    });
    expect(ring.shadow).toContain("inset");
    expect(ring.background).toBe("rgba(0, 0, 0, 0)");

    await open(page, MIXED);
    await expect(page.locator('nav[data-input-rail="person"] [data-input-dot]:not([aria-disabled])')).toHaveCount(12);
    const writes = await settledWrites(page);
    await page.locator("[data-input-rail-list]").click();
    const peer = page.locator('[data-input-origin="peer"]');
    await expect(peer).toBeVisible();
    await expect(page.locator('[data-input-origin="person"]')).toHaveAttribute("aria-pressed", "true");
    await peer.click();
    await expect(peer).toHaveAttribute("aria-pressed", "true");
    await expect(page.locator('nav[data-input-rail="peer"] [data-input-dot]:not([aria-disabled])')).toHaveCount(16);
    await expect(page.locator('[data-input-list="peer"] [data-input-row]')).toHaveCount(16);
    expect((await metrics(page)).writes.length).toBe(writes);
  });

  test("more inputs than room: ▲ +N pages back to earlier ones and ▼ +N forward again", async ({ page }) => {
    await open(page, MANY);
    const up = page.locator('[data-input-cap="up"]');
    await expect(up).toBeVisible();
    await expect(page.locator('[data-input-cap="down"]')).toHaveCount(0);
    const firstShown = () => page.locator("[data-input-dot]").first().getAttribute("data-input-dot");
    const newest = Number(await firstShown());

    // The cap sits inside the rail, whole.
    const capBox = await up.boundingBox();
    const railBox = await page.locator("nav[data-input-rail]").boundingBox();
    expect(capBox!.y).toBeGreaterThanOrEqual(railBox!.y);
    expect(capBox!.y + capBox!.height).toBeLessThanOrEqual(railBox!.y + railBox!.height);

    await up.click();
    const down = page.locator('[data-input-cap="down"]');
    await expect(down).toBeVisible();
    expect(Number(await firstShown())).toBeLessThan(newest);
    await down.click();
    await expect(down).toHaveCount(0);
    expect(Number(await firstShown())).toBe(newest);
  });
});

test.describe("phone: the header button and its sheet", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "mobile-webkit", "the sheet is the phone's");
  });

  test("no rail; the button beside search opens a sheet of rows at least 44px tall, a tap jumps and closes it, nothing written", async ({ page }, testInfo) => {
    await open(page, PERSON);
    const button = page.locator("[data-input-list-button]");
    await expect(button).toBeVisible();
    await expect(page.locator("nav[data-input-rail]")).toHaveCount(0);
    // Beside search, its size: the header's own buttons.
    const box = await button.boundingBox();
    const search = await page.getByRole("button", { name: "在会话中搜索", exact: true }).boundingBox();
    expect(box!.y, "in the header").toBeLessThan(80);
    expect(box!.y).toBeCloseTo(search!.y, 0);
    expect(box!.height).toBe(search!.height);
    expect(Math.abs(box!.x - search!.x), "next to it").toBeLessThan(80);
    const scroller = await page.locator(".transcript-scroll").boundingBox();
    expect(scroller!.x, "no gutter on a phone").toBe(0);

    const writes = await settledWrites(page);
    const asked = (await metrics(page)).inputs.length;
    await button.tap();
    const sheet = page.locator("[data-bottom-sheet]");
    await expect(sheet).toBeVisible();
    const rows = sheet.locator("[data-input-row]");
    await expect(rows).toHaveCount(60);
    await expect(rows.last()).toHaveAttribute("aria-current", "true");
    await expect(rows.last()).toBeInViewport();
    // The list scrolls under its header, which stays in sight.
    await expect(sheet.locator("[data-input-list] [data-label]")).toBeInViewport();
    const heights = await rows.evaluateAll((els) => els.map((el) => el.getBoundingClientRect().height));
    expect(Math.min(...heights)).toBeGreaterThanOrEqual(44);
    await maybeShot(page, `${testInfo.project.name}-sheet`);

    await rows.first().scrollIntoViewIfNeeded();
    await rows.first().tap();
    await expect(sheet).toHaveCount(0);
    await expect.poll(() => rowInSight(page, 0)).toBe(true);
    const end = await metrics(page);
    expect(end.history.at(-1)).toContain("before=");
    expect(end.inputs.length).toBe(asked);
    expect(end.writes.length, `nothing written (${JSON.stringify(end.writes)})`).toBe(writes);
  });

  test("a mixed session switches inside the sheet, to rings; the switch stays in sight over a long list", async ({ page }) => {
    await open(page, MIXED);
    await page.locator("[data-input-list-button]").tap();
    const sheet = page.locator("[data-bottom-sheet]");
    await expect(sheet.locator("[data-input-row]")).toHaveCount(12);
    await expect(sheet.locator("[data-input-row]").last()).toBeInViewport();
    const other = sheet.locator('[data-input-origin="peer"]');
    await expect(other).toBeInViewport();
    await other.tap();
    await expect(sheet.locator('[data-input-list="peer"] [data-input-row]')).toHaveCount(16);
    await expect(other).toBeInViewport();
    const shadow = await sheet.locator('[data-input-row] [data-shape="dot"]').first().evaluate((el) => getComputedStyle(el).boxShadow);
    expect(shadow).toContain("inset");
  });
});

test.describe("a server that cannot list the inputs", () => {
  for (const status of ["404", "403", "503"]) {
    test(`${status}: the window's own prompts, said so, no error and no loop`, async ({ page }, testInfo) => {
      const phone = testInfo.project.name === "mobile-webkit";
      const dialogs: string[] = [];
      page.on("dialog", (d) => {
        dialogs.push(d.message());
        void d.dismiss();
      });
      // On a phone the window of the 320 short turns is a list longer than the sheet.
      await open(page, phone ? MANY : PERSON, `&inputs=${status}`);
      if (phone) {
        await page.locator("[data-input-list-button]").tap();
        await expect(page.locator("[data-bottom-sheet] [data-input-window-only]")).toBeInViewport();
      } else {
        await expect(readyDots(page).first()).toBeVisible();
        await page.locator("[data-input-rail-list]").click();
        await expect(page.locator("[data-input-window-only]")).toBeInViewport();
      }
      const rows = page.locator("[data-input-list] [data-input-row]");
      const indices = await rows.evaluateAll((els) => els.map((el) => Number(el.getAttribute("data-input-row"))));
      expect(indices.length).toBeGreaterThanOrEqual(2);
      for (const index of indices) await expect(page.locator(`.transcript-scroll [data-ti="${index}"]`)).toHaveCount(1);

      const asked = (await metrics(page)).inputs.length;
      // StrictMode asks twice as the view mounts; never more than that.
      expect(asked).toBeLessThanOrEqual(2);
      if (phone) await rows.first().tap();
      else await rows.first().click();
      await expect.poll(() => rowInSight(page, indices[0]!)).toBe(true);
      await page.waitForTimeout(1500);
      expect((await metrics(page)).inputs.length, "not asked again").toBe(asked);
      expect(dialogs).toEqual([]);
      await expect(page.locator('[role="alert"]:visible, [role="alertdialog"]')).toHaveCount(0);
    });
  }
});
