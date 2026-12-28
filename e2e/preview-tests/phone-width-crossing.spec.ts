import { expect, test, type Locator, type Page } from "@playwright/test";

// A phone turned on its side, or a window made narrow, across the phone
// breakpoint (768px) and short of it. What is on the page stays: words half
// written, the focus, a dialog, a terminal, the place in a transcript. What
// was measured for the old width is measured again: a field's height, the
// settings' strip of categories.

const UP = { width: 390, height: 844 };
const LYING = { width: 844, height: 390 };
const SMALL = { up: { width: 375, height: 667 }, lying: { width: 667, height: 375 } };
const WINDOW = { width: 1280, height: 800 };
const LONG = "Read the review, fix what it found, run the tests again and say what changed. ".repeat(3).trim();

async function open(page: Page, scenario: string) {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
  await page.evaluate(() => document.fonts.ready);
}
const mark = (field: Locator) => field.evaluate((el) => el.setAttribute("data-before-crossing", ""));

/** Turned there and back: `field` is the very same one, with `says` in it and the focus. */
async function survives(page: Page, field: Locator, says: string) {
  await mark(field);
  for (const size of [LYING, UP, LYING]) {
    await page.setViewportSize(size);
    await page.waitForTimeout(200);
    await expect(field).toHaveAttribute("data-before-crossing", "");
    await expect(field).toHaveValue(says);
    await expect(field).toBeFocused();
  }
}

test("a scheduled task half written is still there on the turned phone, with its options open", async ({ page }) => {
  await page.setViewportSize(UP);
  await open(page, "settings-schedules");
  await page.getByRole("button", { name: "new task" }).first().click();
  await page.locator("[data-schedule-more] > button").click();
  const name = page.locator('[data-schedule-more] input[aria-label="name"]');
  await name.fill("Half a name");
  const prompt = page.locator("[data-schedule-editor] textarea").first();
  await prompt.fill("Half a task");
  await survives(page, prompt, "Half a task");
  await expect(name).toHaveValue("Half a name");
});

test("a message for later half written is still there, in its dialog over the session", async ({ page }) => {
  await page.setViewportSize(UP);
  await open(page, "session-schedules");
  await page.getByRole("button", { name: "session actions" }).click();
  await page.getByRole("menuitem", { name: "send a message later" }).click();
  const message = page.locator("[data-message-text]");
  await message.fill("Half a message");
  await survives(page, message, "Half a message");
  await expect(page.getByRole("dialog")).toHaveCount(1);
});

test("with a pane beside it, the session's draft stays as the window is made narrow, and the pane is back afterwards", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone shows the routed view alone: no split");
  await page.setViewportSize(WINDOW);
  await open(page, "session-schedules");
  const field = page.locator('[data-composer] textarea').first();
  await field.click();
  await page.keyboard.press("ControlOrMeta+d");
  await expect(page.locator("[data-pane-id]")).toHaveCount(2);
  await field.fill("Half a thought");
  await mark(field);
  await page.setViewportSize({ width: 700, height: 800 });
  await expect(page.locator("[data-pane-id]")).toHaveCount(0);
  await expect(page.locator('[data-composer] textarea:visible')).toHaveCount(1);
  await expect(field).toHaveAttribute("data-before-crossing", "");
  await expect(field).toHaveValue("Half a thought");
  expect(await field.evaluate((el) => el.closest("[data-composer]")!.getBoundingClientRect().width), "all of the window's width").toBeGreaterThan(640);
  await page.setViewportSize(WINDOW);
  await expect(page.locator("[data-pane-id]")).toHaveCount(2);
  await expect(field).toHaveAttribute("data-before-crossing", "");
  await expect(field).toHaveValue("Half a thought");
});

/** How far the field is from the height its words need at this width (or from the most it may have), in pixels. */
const spare = (field: Locator) =>
  field.evaluate((el: HTMLTextAreaElement) => {
    const copy = el.cloneNode() as HTMLTextAreaElement;
    copy.value = el.value;
    Object.assign(copy.style, { height: "0", minHeight: "0", width: `${el.offsetWidth}px`, position: "absolute", visibility: "hidden" });
    el.after(copy);
    const needs = copy.scrollHeight;
    copy.remove();
    const { minHeight, maxHeight } = getComputedStyle(el);
    const right = Math.max(parseFloat(minHeight) || 0, Math.min(needs, (parseFloat(maxHeight) || Infinity) - 2));
    const off = Math.round(el.clientHeight - right);
    return Math.abs(off) <= 2 ? 0 : off;
  });

for (const [where, scenario, selector] of [
  ["a session's composer", "session-schedules", "[data-composer] textarea"],
  ["a new session's", "session-new", "[data-composer] textarea"],
] as const) {
  test(`${where} is as high as its words need at any width`, async ({ page }) => {
    await page.setViewportSize(UP);
    await open(page, scenario);
    const field = page.locator(selector).first();
    await field.fill(LONG);
    // Across the breakpoint, and on either side of it.
    for (const size of [LYING, UP, SMALL.lying, SMALL.up, WINDOW, { width: 1000, height: 800 }]) {
      await page.setViewportSize(size);
      await expect.poll(() => spare(field), { message: `${size.width}px wide` }).toBe(0);
    }
  });
}

// Where the browser sizes such a field by itself (`field-sizing`), there is nothing to go stale.
test("a chat's field is as high as its words need at any width, in a browser that does not see to it", async ({ page }) => {
  await page.addInitScript(() => {
    const supports = CSS.supports.bind(CSS) as (...asked: string[]) => boolean;
    CSS.supports = ((...asked: string[]) => !asked.join(":").includes("field-sizing") && supports(...asked)) as typeof CSS.supports;
  });
  await page.setViewportSize(UP);
  await page.goto("/chat/new?scenario=voice-idle&theme=light&lang=en&chrome=0");
  await page.addStyleTag({ content: "textarea { field-sizing: fixed !important }" });
  const start = page.locator("[data-chat-new-composer]");
  await start.getByRole("tab").last().click();
  await start.locator("textarea").fill("hello");
  await start.locator("textarea").press("ControlOrMeta+Enter");
  await expect(page).toHaveURL(/\/chat\/[^/]+\/[^/?]+/);
  const field = page.locator("textarea:visible").last();
  await field.fill(LONG);
  for (const size of [LYING, UP, SMALL.lying, SMALL.up]) {
    await page.setViewportSize(size);
    await expect.poll(() => spare(field), { message: `${size.width}px wide` }).toBe(0);
  }
});

test("the settings' strip brings the category back into sight, and is left alone while it is", async ({ page }) => {
  await page.setViewportSize(WINDOW);
  await open(page, "settings-schedules");
  await expect(page.locator("[data-schedule]").first()).toBeVisible();
  const tab = page.locator('[role="tab"][data-settings-section="scheduled tasks"]');
  const place = () => tab.evaluate((el) => {
    let box = el.parentElement!;
    while (getComputedStyle(box).overflowX !== "auto") box = box.parentElement!;
    const [at, seen] = [el.getBoundingClientRect(), box.getBoundingClientRect()];
    return { scrolled: Math.round(box.scrollLeft), whole: at.left >= seen.left - 1 && at.right <= seen.right + 1 };
  });
  await page.setViewportSize(UP);
  await expect.poll(async () => (await place()).whole, { message: "in sight after the window was made narrow" }).toBe(true);
  await page.setViewportSize(SMALL.up);
  await expect.poll(async () => (await place()).whole, { message: "and in a narrower one still" }).toBe(true);
  // In sight somewhere in the middle, it is not moved.
  await page.getByRole("tab", { name: "voice input" }).click();
  await expect(page.getByRole("tab", { name: "voice input" })).toHaveAttribute("aria-selected", "true");
  await tab.evaluate((el) => {
    let box = el.parentElement!;
    while (getComputedStyle(box).overflowX !== "auto") box = box.parentElement!;
    box.scrollLeft += box.querySelector('[aria-selected="true"]')!.getBoundingClientRect().left - box.getBoundingClientRect().left - 60;
  });
  const { scrolled } = await place();
  expect(scrolled).toBeGreaterThan(0);
  await page.setViewportSize(UP);
  await page.waitForTimeout(300);
  expect((await place()).scrolled).toBe(scrolled);
});

/** Watched from here on: was the composer ever drawn collapsed, or the focus let go? */
const watch = (page: Page) =>
  page.locator("[data-composer]").first().evaluate((card) => {
    const seen = ((window as unknown as { seen: string[] }).seen = [] as string[]);
    new MutationObserver(() => card.hasAttribute("data-composer-collapsed") && seen.push("collapsed")).observe(card, { attributes: true });
    card.addEventListener("focusout", () => seen.push("left"));
  });
const watched = (page: Page) => page.evaluate(() => (window as unknown as { seen: string[] }).seen);

test("an empty message field clicked into stays open under the caret as the phone is turned upright", async ({ page }) => {
  await page.setViewportSize(LYING);
  await open(page, "workspace-default");
  const card = page.locator("[data-composer]").first();
  const field = card.locator("textarea");
  await field.click();
  await watch(page);
  for (const size of [UP, LYING, UP]) {
    await page.setViewportSize(size);
    await page.waitForTimeout(300);
    await expect(field).toBeFocused();
    await expect(card).not.toHaveAttribute("data-composer-collapsed", "");
  }
  expect(await watched(page)).toEqual([]);
  expect(await card.evaluate((el) => el.getBoundingClientRect().height)).toBeGreaterThan(80);
});

test("an empty message field left while the phone lay on its side is folded once it is upright", async ({ page }) => {
  await page.setViewportSize(UP);
  await open(page, "workspace-default");
  const card = page.locator("[data-composer]").first();
  const field = card.locator("textarea");
  await field.click();
  await expect(card).not.toHaveAttribute("data-composer-collapsed", "");
  await page.setViewportSize(LYING);
  await page.locator(".transcript-scroll").first().click({ position: { x: 5, y: 60 } });
  await expect(field).not.toBeFocused();
  for (const size of [UP, LYING, UP]) {
    await page.setViewportSize(size);
    if (size === UP) await expect(card).toHaveAttribute("data-composer-collapsed", "");
    else await expect(card).not.toHaveAttribute("data-composer-collapsed", "");
  }
  // And opens as ever.
  await field.click();
  await expect(card).not.toHaveAttribute("data-composer-collapsed", "");
});

test("what was opened from a place the other side does not have is closed there", async ({ page, isMobile }) => {
  // The settings' device picker: over the page on a phone, in the panel beside it on a desktop.
  await page.setViewportSize(UP);
  await open(page, "settings-multi-device");
  const picker = page.getByTestId("device-picker").filter({ visible: true });
  const popup = page.getByRole("dialog");
  for (const size of [LYING, UP]) {
    await picker.click();
    await expect(popup).toBeVisible();
    await page.setViewportSize(size);
    await expect(popup).toHaveCount(0);
  }
  await expect(picker).toBeVisible();
  if (isMobile) return;
  // A session's menu, right-clicked in the list beside the session.
  await page.setViewportSize(WINDOW);
  await open(page, "workspace-default");
  await page.locator("[data-ctx-row]").nth(1).click({ button: "right" });
  await expect(page.getByRole("menu")).toBeVisible();
  await page.setViewportSize({ width: 700, height: 800 });
  await expect(page.getByRole("menu")).toHaveCount(0);
});

test("a terminal stays the one it was", async ({ page }) => {
  await page.setViewportSize(UP);
  await open(page, "workspace-split");
  const terminal = page.locator(".xterm").first();
  await terminal.waitFor();
  await terminal.evaluate((el) => el.setAttribute("data-before-crossing", ""));
  const screens = await page.locator(".xterm").count();
  for (const size of [LYING, UP]) {
    await page.setViewportSize(size);
    await page.waitForTimeout(300);
    await expect(terminal).toHaveAttribute("data-before-crossing", "");
    await expect(page.locator(".xterm")).toHaveCount(screens);
  }
});

/** The first message whole on the screen, and how far below the top it begins. */
const reading = (page: Page) =>
  page.evaluate(() => {
    const box = [...document.querySelectorAll<HTMLElement>(".overflow-y-auto")].filter((el) => el.checkVisibility() && /Turn #/.test(el.textContent ?? "")).at(-1)!;
    const top = box.getBoundingClientRect().top;
    const first = [...box.querySelectorAll("p, div")].find((el) => el.children.length === 0 && /^(Turn|Batch) #\d+/.test(el.textContent ?? "") && el.getBoundingClientRect().top >= top)!;
    return { says: first.textContent, below: Math.round(first.getBoundingClientRect().top - top), left: Math.round(box.scrollHeight - box.clientHeight - box.scrollTop) };
  });

test("a transcript read halfway up is in the same place once the phone is turned back, and one at its end stays at the end", async ({ page, isMobile }) => {
  test.skip(isMobile, "scrolled with a wheel");
  await page.setViewportSize(UP);
  await open(page, "session-long-history");
  await expect(page.getByText(/^Turn #418/).last()).toBeVisible();
  for (const size of [LYING, UP, LYING]) {
    await page.setViewportSize(size);
    // The room under the last message is not always scrolled to.
    await expect.poll(async () => (await reading(page)).left, { message: "at its end" }).toBeLessThan(40);
  }
  await page.setViewportSize(UP);
  await page.mouse.move(200, 400);
  for (let i = 0; i < 6; i++) {
    await page.mouse.wheel(0, -500);
    await page.waitForTimeout(60);
  }
  await expect.poll(async () => (await reading(page)).left, { message: "scrolled up into the transcript" }).toBeGreaterThan(1_000);
  await page.waitForTimeout(400);
  const was = await reading(page);
  await page.setViewportSize(LYING);
  await page.waitForTimeout(500);
  expect((await reading(page)).left, "not thrown to either end").toBeGreaterThan(1_000);
  await page.setViewportSize(UP);
  await page.waitForTimeout(500);
  expect(await reading(page)).toEqual(was);
});
