import { expect, test, type Page } from "@playwright/test";

const at = (schedule = "", scenario = "settings-schedules") =>
  `/settings?section=scheduled%20tasks${schedule && `&schedule=${encodeURIComponent(schedule)}`}&scenario=${scenario}&lang=en&chrome=0`;
const form = (page: Page) => page.locator("[data-schedule-editor=new], [data-schedule-editor=edit]");
const prompt = (page: Page) => form(page).locator("[data-composer] textarea");
const save = (page: Page) => page.locator("[data-schedule-save]");
const row = (page: Page, id: string) => page.locator(`[data-schedule="${id}"]`);

async function openForm(page: Page, schedule: string) {
  await page.goto(at(schedule));
  await expect(form(page)).toBeVisible();
  // The logins and the models are in: the composer's chips have settled.
  await expect(form(page).getByRole("combobox", { name: "model" })).toBeVisible();
}

/** What sticks out of the form, or lies outside the window: its scroll area is the only thing that moves. */
async function sticksOut(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    if (document.documentElement.scrollWidth > innerWidth) out.push("the document scrolls sideways");
    const area = document.querySelector("[data-schedule-editor] [data-settings-page]")!;
    if (area.scrollWidth > area.clientWidth) out.push(`the form scrolls sideways by ${area.scrollWidth - area.clientWidth}`);
    for (const el of document.querySelectorAll("[data-schedule-editor] :is(button, input, textarea, [role=combobox])")) {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && (rect.right > innerWidth + 1 || rect.left < -1)) {
        out.push(`${el.getAttribute("aria-label") ?? el.textContent} is from ${rect.left} to ${rect.right} of ${innerWidth}`);
      }
    }
    const button = document.querySelector("[data-schedule-save]")!.getBoundingClientRect();
    if (button.bottom > innerHeight || button.top < 0) out.push("save is out of sight");
    return out;
  });
}

for (const [what, schedule] of [
  ["a new task", "new"],
  ["a recurring one", "sched-daily-digest"],
  ["a one-time one, on another agent", "sched-once-cleanup"],
  ["one from an older version", "sched-nightly-bench"],
] as const) {
  test(`the form fits at any width, with save in sight · ${what}`, async ({ page, isMobile }) => {
    await openForm(page, schedule);
    await page.locator("[data-schedule-more] > button").click();
    for (const width of isMobile ? [320, 390, 430] : [768, 1024, 1440, 1920]) {
      await page.setViewportSize({ width, height: isMobile ? 700 : 900 });
      await expect.poll(() => sticksOut(page), { message: `at ${width}px` }).toEqual([]);
    }
  });
}

test("a finger can hit every control of the form", async ({ page, isMobile }) => {
  test.skip(!isMobile, "the sizes are the coarse pointer's");
  await openForm(page, "new");
  await page.locator("[data-schedule-more] > button").click();
  await page.getByRole("combobox", { name: "how often" }).click();
  await page.getByRole("option", { name: "every week" }).click();
  await expect(page.locator("[data-weekday]")).toHaveCount(7);
  const small = await page.evaluate(() =>
    [...document.querySelectorAll("[data-schedule-editor] :is(button, input, [role=combobox])")]
      // The composer and the directories are the new session's own, and as big as there.
      .filter((el) => !el.closest("[data-schedule-composer], [data-recent-directories], [data-other-directory]"))
      // Nor the field a select keeps for a browser's own forms, which nobody sees.
      .filter((el) => el.getAttribute("aria-hidden") !== "true")
      .map((el) => ({ what: el.getAttribute("aria-label") ?? el.textContent, width: el.getBoundingClientRect().width, height: el.getBoundingClientRect().height }))
      .filter((c) => c.width > 0 && c.height < 43.5),
  );
  expect(small).toEqual([]);
});

test("on a phone the form has the screen, with the composer and save at the bottom", async ({ page, isMobile }) => {
  test.skip(!isMobile, "a desktop reads it from the top");
  await openForm(page, "new");
  await prompt(page).fill("Check the lockfile.");
  const places = await page.evaluate(() => {
    const bottom = (selector: string) => Math.round(document.querySelector(selector)!.getBoundingClientRect().bottom);
    const top = (selector: string) => Math.round(document.querySelector(selector)!.getBoundingClientRect().top);
    return { composer: bottom("[data-schedule-composer]"), footer: top("[data-schedule-footer]"), end: bottom("[data-schedule-footer]"), window: innerHeight };
  });
  expect(Math.abs(places.composer - places.footer)).toBeLessThanOrEqual(1);
  expect(places.end).toBe(places.window);
});

test("a task is made by keyboard alone", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone has no keyboard");
  await page.goto(at());
  await page.locator("[data-schedule-new]").press("Enter");
  await expect(prompt(page)).toBeFocused();
  await page.keyboard.type("Check the lockfile.");
  await page.getByRole("combobox", { name: "how often" }).focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("option", { name: "every day" })).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-when-field=weekly]")).toBeVisible();
  await page.locator('[data-weekday="1"]').focus();
  await page.keyboard.press("Space");
  await expect(page.locator('[data-weekday="1"]')).toHaveAttribute("aria-pressed", "false");
  await expect(save(page)).toBeEnabled();
  await save(page).focus();
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-schedules-page=list]")).toBeVisible();
  await expect(page.locator("[data-schedules-list]").getByText("Check the lockfile.", { exact: true })).toBeVisible();
});

test("back from the form, the list is where it was, however one goes back", async ({ page }) => {
  await page.goto(at("", "settings-schedules-many"));
  const open = row(page, "sched-hourly-audit").locator("button[aria-controls][aria-expanded]").first();
  await open.click();
  await expect(row(page, "sched-hourly-audit").locator("[data-schedule-run]").first()).toBeVisible();
  const top = () => page.evaluate(() => Math.round(document.querySelector("[data-settings-page]")!.scrollTop));
  for (const back of [() => page.locator("[data-schedule-back]").click(), () => page.goBack()]) {
    await page.locator('[data-schedule^="sched-build-runner-"]').last().locator('button[aria-haspopup="menu"]').click();
    const edit = page.getByRole("menuitem", { name: "edit" });
    await expect(edit).toBeVisible();
    // Reaching for the row has moved the list already: this is where it is left.
    const was = await top();
    expect(was).toBeGreaterThan(200);
    await edit.click();
    await expect(form(page)).toBeVisible();
    await back();
    await expect(page.locator("[data-schedules-page=list]")).toBeVisible();
    await expect(open).toHaveAttribute("aria-expanded", "true");
    await expect(row(page, "sched-hourly-audit").locator("[data-schedule-run]").first()).toBeAttached();
    expect(Math.abs((await top()) - was)).toBeLessThanOrEqual(1);
  }
});

test("a reload keeps the form open, on the same task", async ({ page }) => {
  await page.goto(at());
  await row(page, "sched-daily-digest").locator('button[aria-haspopup="menu"]').click();
  await page.getByRole("menuitem", { name: "edit" }).click();
  await expect(page).toHaveURL(/schedule=sched-daily-digest/);
  await openForm(page, "sched-daily-digest");
  await expect(prompt(page)).toHaveValue(/Check the lockfile for outdated packages/);
});

test("the browser's own back asks before changes are lost, and staying keeps the address and the form", async ({ page }) => {
  await page.goto(at());
  await page.locator("[data-schedule-new]").click();
  await expect(form(page)).toBeVisible();
  await prompt(page).fill("Half a thought");
  const question = page.getByRole("dialog");

  await page.goBack({ waitUntil: "commit" });
  await expect(question).toContainText("Leave without saving?");
  await question.getByRole("button", { name: "keep editing" }).click();
  await expect(question).toBeHidden();
  await expect(prompt(page)).toHaveValue("Half a thought");
  await expect(page).toHaveURL(/schedule=new/);

  await page.goBack({ waitUntil: "commit" });
  await question.getByRole("button", { name: "leave" }).click();
  await expect(page.locator("[data-schedules-page=list]")).toBeVisible();
  await expect(page).not.toHaveURL(/schedule=/);
});

test("the browser's back does not leave from under a question about the old task", async ({ page }) => {
  await page.goto(at());
  await row(page, "sched-nightly-bench").locator('button[aria-haspopup="menu"]').click();
  await page.getByRole("menuitem", { name: "edit" }).click();
  await page.getByRole("button", { name: "copy it to a new task" }).click();
  await expect(page.locator("[data-schedule-editor=new]")).toBeVisible();
  await save(page).click();
  const question = page.getByRole("dialog");
  await expect(question).toContainText("Delete the old one and its run records?");

  await page.goBack({ waitUntil: "commit" });
  await expect(page).toHaveURL(/schedule=replace/);
  await expect(question).toContainText("Delete the old one and its run records?");
  await question.getByRole("button", { name: "keep it, switched off" }).click();
  await expect(question).toBeHidden();
  await expect(page.locator("[data-schedules-page=list]")).toBeVisible();
  await expect(page).not.toHaveURL(/schedule=/);
});

test("another category of the settings asks too, and so does a reload", async ({ page, isMobile }) => {
  await openForm(page, "new");
  await prompt(page).fill("Half a thought");
  if (!isMobile) {
    await page.locator('aside [data-settings-section="general"]').click();
    await page.getByRole("dialog").getByRole("button", { name: "keep editing" }).click();
    await expect(prompt(page)).toHaveValue("Half a thought");
  }
  // The browser asks this one in its own words.
  const asked = page.waitForEvent("dialog");
  void page.reload().catch(() => undefined);
  const dialog = await asked;
  expect(dialog.type()).toBe("beforeunload");
  await dialog.dismiss();
  await expect(prompt(page)).toHaveValue("Half a thought");
});

test("on a phone the app's own bars are gone only while a form is there", async ({ page, isMobile }) => {
  test.skip(!isMobile, "wider, they never go");
  const categories = page.locator('header [data-settings-section="general"]');
  const sections = page.locator("nav.pb-safe");
  await openForm(page, "new");
  await expect(categories).toBeHidden();
  await expect(sections).toBeHidden();
  await page.locator("[data-schedule-back]").click();
  await expect(categories).toBeVisible();
  await expect(sections).toBeVisible();

  for (const [what, address] of [
    ["a device from before the form", at("new", "settings-schedules-old-device")],
    ["no category in the address", "/settings?schedule=new&scenario=settings-schedules&lang=en&chrome=0"],
    ["an empty one", "/settings?section=scheduled%20tasks&schedule=&scenario=settings-schedules&lang=en&chrome=0"],
  ] as const) {
    await test.step(what, async () => {
      await page.goto(address);
      await expect(categories).toBeVisible();
      await expect(sections).toBeVisible();
    });
  }
});
