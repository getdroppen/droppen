import { expect, test, type Page } from "@playwright/test";

const at = (scenario = "session-schedules") => `/?scenario=${scenario}&lang=en&chrome=0`;
const form = (page: Page) => page.getByRole("dialog", { name: "send a message later" });
const message = (page: Page) => page.locator("[data-message-text]");
const save = (page: Page) => page.locator("[data-schedule-save]");

async function openMenu(page: Page) {
  await page.getByRole("button", { name: "session actions" }).click();
}

async function openForm(page: Page) {
  await page.goto(at());
  await openMenu(page);
  await page.getByRole("menuitem", { name: "send a message later" }).click();
  await expect(message(page)).toBeVisible();
}

/** What sticks out of the dialog, or lies outside the window. */
async function sticksOut(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    if (document.documentElement.scrollWidth > innerWidth) out.push("the document scrolls sideways");
    const dialog = document.querySelector('[role="dialog"]')!;
    const box = dialog.getBoundingClientRect();
    if (box.left < 0 || box.right > innerWidth + 1 || box.top < 0 || box.bottom > innerHeight + 1) out.push(`the dialog is at ${JSON.stringify(box)}`);
    for (const el of dialog.querySelectorAll("button, input, textarea, [role=combobox]")) {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && (rect.right > box.right + 1 || rect.left < box.left - 1)) out.push(`${el.getAttribute("aria-label") ?? el.textContent} sticks out`);
    }
    const button = document.querySelector("[data-schedule-save]")!.getBoundingClientRect();
    if (button.bottom > innerHeight || button.top < 0) out.push("save is out of sight");
    return out;
  });
}

test("the form fits at any width, with every option open and save in sight", async ({ page, isMobile }) => {
  await openForm(page);
  await page.locator("[data-schedule-more] > button").click();
  for (const width of isMobile ? [320, 390, 430] : [768, 1024, 1440, 1920]) {
    await page.setViewportSize({ width, height: isMobile ? 664 : 700 });
    expect(await sticksOut(page), `${width}px`).toEqual([]);
  }
});

test("on a phone the form has the whole screen, and a finger can hit every control", async ({ page, isMobile }) => {
  test.skip(!isMobile, "a mouse needs less");
  await openForm(page);
  await page.locator("[data-schedule-more] > button").click();
  const { width, height } = page.viewportSize()!;
  const box = (await form(page).boundingBox())!;
  expect([box.x, box.y, box.width, box.height].map(Math.round)).toEqual([0, 0, width, height]);
  const small = await form(page).evaluate((dialog) =>
    [...dialog.querySelectorAll("button, input, textarea, [role=combobox]")]
      // Every dialog's own cross, and the field a select keeps for a browser's own forms, which nobody sees.
      .filter((el) => el.getAttribute("aria-label") !== "close" && el.getAttribute("aria-hidden") !== "true")
      .map((el) => ({ what: el.getAttribute("aria-label") ?? el.textContent, width: el.getBoundingClientRect().width, height: el.getBoundingClientRect().height }))
      .filter((c) => c.width > 0 && c.height < 43.5),
  );
  expect(small).toEqual([]);
});

test("a message is scheduled by keyboard alone, and the session is still there", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone has no keyboard");
  await page.goto(at());
  await page.getByRole("button", { name: "session actions" }).focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("menuitem", { name: "rename session" })).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await expect(page.getByRole("menuitem", { name: "send a message later" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(message(page)).toBeFocused();
  await page.keyboard.type("Read the review.");
  for (let i = 0; i < 25 && !(await save(page).evaluate((el) => el === document.activeElement)); i++) await page.keyboard.press("Tab");
  await expect(save(page)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-message-scheduled]")).toContainText("Scheduled. Next:");
  await expect(page.locator("[data-message-done]")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(form(page)).toBeHidden();
  await expect(page).toHaveURL(/sessions\/claude\/sess-checkout-retry/);
  await expect(page.getByRole("button", { name: "session actions" })).toBeVisible();
});

test("closing with something written asks once, by the key, the cross and a press beside it", async ({ page, isMobile }) => {
  await openForm(page);
  await message(page).fill("Half a thought");
  const question = page.getByRole("dialog", { name: "please confirm" });
  // Up, with the keys on it; and gone, with the keys back on the form.
  const asked = async () => {
    await expect(question).toContainText("Leave without saving?");
    await expect(question.getByRole("button", { name: "leave" })).toBeFocused();
  };
  const back = async () => {
    await expect(question).toBeHidden();
    await expect.poll(() => form(page).evaluate((dialog) => dialog.contains(document.activeElement))).toBe(true);
    await expect(message(page)).toHaveValue("Half a thought");
  };
  const ways: [string, () => Promise<void>][] = [
    ["the key", () => page.keyboard.press("Escape")],
    ["the cross", () => form(page).getByRole("button", { name: "close" }).click()],
  ];
  // On a phone there is no beside.
  if (!isMobile) ways.push(["beside it", () => page.mouse.click(5, 5)]);
  for (const [way, close] of ways) {
    await test.step(way, async () => {
      await close();
      await asked();
      await question.getByRole("button", { name: "keep editing" }).click();
      await back();
    });
  }
  // The key that answers does not close the form as well, nor ask again.
  await page.keyboard.press("Escape");
  await asked();
  await page.keyboard.press("Escape");
  await back();

  await page.keyboard.press("Escape");
  await asked();
  await question.getByRole("button", { name: "leave" }).click();
  await expect(form(page)).toBeHidden();
});

test("archiving a session tasks send to says which, and cancel keeps it", async ({ page }) => {
  await page.goto(at());
  await openMenu(page);
  await page.getByRole("menuitem", { name: "archive session" }).click();
  const question = page.getByRole("dialog", { name: "archive session" });
  await expect(question).toContainText("Scheduled tasks still send or report here (2): Stand-up reminder, Clean up the preview branch.");
  await question.getByText("cancel", { exact: true }).click();
  await expect(question).toBeHidden();
  await expect(page.getByRole("button", { name: "session actions" })).toBeVisible();
});
