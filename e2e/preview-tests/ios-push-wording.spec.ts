import { expect, test } from "@playwright/test";

const IOS_TAB_HINT =
  "On an iPhone or iPad, notifications need Droppen on your home screen. Tap Share, then “Add to Home Screen”. Open Droppen from there (you may have to sign in again), then turn on push notifications in Settings.";

test("iPhone browser tab explains how to enable push notifications from the home screen", async ({ page }, testInfo) => {
  test.skip(testInfo.project.name !== "mobile-webkit", "iPhone WebKit lacks PushManager");

  await page.goto("/settings?lang=en&chrome=0");

  const notifications = page.locator("section[data-settings-group]", {
    has: page.locator("h2[data-settings-heading]", { hasText: /^notifications$/i }),
  });
  await expect(notifications).toBeVisible();
  await notifications.scrollIntoViewIfNeeded();

  const hint = notifications.getByText(IOS_TAB_HINT, { exact: true });
  await expect(hint).toBeVisible();
  await expect(notifications.getByText("unavailable", { exact: true })).toBeVisible();
  await expect(page.locator("body")).not.toContainText(/service worker/i);

  for (const width of [390, 320]) {
    if (width !== 390) await page.setViewportSize({ width, height: 640 });
    await expect(hint).toBeVisible();
    const overflow = await notifications.evaluate((el) => ({
      sectionOverflow: el.scrollWidth - el.clientWidth,
      docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    }));
    expect(overflow.sectionOverflow, `section horizontal overflow at ${width}px`).toBeLessThanOrEqual(1);
    expect(overflow.docOverflow, `document horizontal overflow at ${width}px`).toBeLessThanOrEqual(1);
  }
});
