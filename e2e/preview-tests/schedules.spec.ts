import { expect, test, type Page } from "@playwright/test";

const at = (scenario: string) => `/settings?section=scheduled%20tasks&scenario=${scenario}&lang=en&chrome=0`;
const row = (page: Page, id: string) => page.locator(`[data-schedule="${id}"]`);

async function sideways(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    if (document.documentElement.scrollWidth > innerWidth) out.push("the document scrolls sideways");
    const pane = document.querySelector("[data-schedules-page]")!;
    const right = Math.min(innerWidth, pane.getBoundingClientRect().right) + 1;
    for (const el of pane.querySelectorAll("li, button, a, [role=switch], [data-list-details]")) {
      const rect = el.getBoundingClientRect();
      // One in a line cut short with "…" goes on under the cut.
      let cut = el.parentElement;
      while (cut && cut !== pane && getComputedStyle(cut).textOverflow !== "ellipsis") cut = cut.parentElement;
      if (cut === pane && rect.width > 0 && rect.right > right) {
        out.push(`${el.tagName} ${el.closest("[data-schedule]")?.getAttribute("data-schedule") ?? ""} ends at ${rect.right} of ${right}`);
      }
    }
    return out;
  });
}

for (const scenario of ["settings-schedules", "settings-schedules-many"]) {
  test(`nothing runs off the side of the list, closed or open, at any width · ${scenario}`, async ({ page, isMobile }) => {
    await page.goto(at(scenario));
    await expect(row(page, "sched-daily-digest")).toBeVisible();
    if (scenario === "settings-schedules-many") expect(await page.locator("[data-schedule]").count()).toBeGreaterThan(50);
    for (const id of ["sched-daily-digest", "sched-standup-note", "sched-nightly-bench"]) {
      await row(page, id).locator("button[aria-controls][aria-expanded]").first().click();
      await expect(row(page, id).locator("[data-schedule-run]").first()).toBeVisible();
    }
    for (const width of isMobile ? [320, 390, 430] : [768, 1024, 1440, 1920]) {
      await page.setViewportSize({ width, height: 900 });
      await expect.poll(() => sideways(page), { message: `at ${width}px` }).toEqual([]);
    }
  });
}

test("a finger can hit every control of a row and of its runs", async ({ page, isMobile }) => {
  test.skip(!isMobile, "the sizes are the coarse pointer's");
  await page.goto(at("settings-schedules"));
  await row(page, "sched-daily-digest").locator("button[aria-controls][aria-expanded]").first().click();
  await expect(row(page, "sched-daily-digest").locator("[data-schedule-run]")).toHaveCount(5);
  const small = await page.evaluate(() =>
    [...document.querySelectorAll("[data-schedules-page] button, [data-schedules-page] a, [data-schedules-page] [role=switch]")]
      // Not the links inside a sentence, nor a waiting task's name, which opens what the button beside it does.
      .filter((el) => getComputedStyle(el).display !== "inline" && !el.closest("[data-pending-schedule] [data-list-main]"))
      .map((el) => {
        // A control may be drawn small and take the touch in an area around it.
        const rect = el.getBoundingClientRect();
        const pads = ["::before", "::after"].map((pseudo) => {
          const style = getComputedStyle(el, pseudo);
          return style.content === "none" || style.position !== "absolute" ? 0 : parseFloat(style.height) || 0;
        });
        return {
          what: el.getAttribute("aria-label") ?? el.textContent,
          width: rect.width,
          height: Math.max(rect.height, ...pads),
          // The caret, the switch and the menu of every list in the app.
          least: el.closest("[data-list-summary]") ? 36 : 44,
        };
      })
      .filter((c) => c.width > 0 && c.height < c.least - 0.5),
  );
  expect(small).toEqual([]);
});

test("a run leads into its session, and back to the list", async ({ page }) => {
  await page.goto(at("settings-schedules"));
  await row(page, "sched-daily-digest").locator("button[aria-controls][aria-expanded]").first().click();
  await page.locator('[data-schedule-run="run-sched-daily-digest-14"] a').click();
  await expect(page).toHaveURL(/\/sessions\/claude\/sess-checkout-retry$/);
  await page.goBack();
  await expect(row(page, "sched-daily-digest")).toBeVisible();
});

test("a task is switched, run and deleted by keyboard alone", async ({ page, isMobile }) => {
  test.skip(isMobile, "a phone has no keyboard");
  await page.goto(at("settings-schedules"));
  const task = row(page, "sched-daily-digest");
  const toggle = task.getByRole("switch");
  await toggle.focus();
  await page.keyboard.press("Space");
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  await expect(task.locator("[data-schedule-next]")).toHaveText("paused");

  const menu = page.locator('[data-testid="actions-schedule-sched-daily-digest"]');
  await menu.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("menuitem", { name: "run now" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(task.locator("[data-schedule-run]").first()).toContainText("by hand");
  await expect(menu).toBeFocused();

  await page.keyboard.press("Enter");
  await expect(page.getByRole("menu")).toBeVisible();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await page.getByRole("dialog").getByRole("button", { name: "delete", exact: true }).press("Enter");
  await expect(task).toHaveCount(0);
  await expect(page.locator("[data-schedule-new]")).toBeFocused();
});

test("another device's times are said to be its own, by its name", async ({ page }) => {
  await page.goto(at("settings-multi-device"));
  await expect(page.locator("[data-schedule-clock]")).toContainText(/^Recurring times are (?!this device).+'s\./);
});

test("a device from before run records keeps the page it had", async ({ page }) => {
  await page.goto(at("settings-schedules-old-device"));
  await expect(page.locator("[data-scheduled-tasks-list]")).toBeVisible();
  await expect(page.locator("[data-legacy-schedules]")).toContainText("Update this device");
  await expect(page.locator("[data-schedules-page]")).toHaveCount(0);
});

test("a device that fails says why and is asked again", async ({ page }) => {
  await page.goto(at("settings-schedules-error"));
  const failed = page.locator('[data-schedules-page="error"]');
  await expect(failed.getByRole("alert")).toContainText("the schedules could not be read");
  await expect(failed.getByRole("button", { name: "retry" })).toBeVisible();
  await expect(page.locator("[data-scheduled-tasks-list]")).toHaveCount(0);
});
