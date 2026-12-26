import { expect, test } from "@playwright/test";

test.describe("VS Code availability in cloud vs local mode", () => {
  test("cloud mode (home device): rail + menu omits vscode and shows no app icons", async ({ page, isMobile }) => {
    test.skip(isMobile, "rail + menu is desktop-only");
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto("/?scenario=cloud-hub-offline&lang=en&chrome=0", { waitUntil: "domcontentloaded" });

    const plus = page.locator('nav button[title="new…"]');
    await expect(plus).toBeVisible();
    await expect(page.locator('nav a[href^="/apps/"]')).toHaveCount(0);

    await plus.click();
    await expect(page.getByRole("menuitem", { name: /session/i })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "screen" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "vscode" })).toHaveCount(0);
  });

  test("cloud mode (second device): rail + menu omits vscode and shows no app icons", async ({ page, isMobile }) => {
    test.skip(isMobile, "rail + menu is desktop-only");
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    const plus = page.locator('nav button[title="new…"]');
    await expect(plus).toBeVisible();
    await expect(page.locator('nav a[href^="/apps/"]')).toHaveCount(0);

    await plus.click();
    await expect(page.getByRole("menuitem", { name: /session/i })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "screen" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "vscode" })).toHaveCount(0);
  });

  test("cloud mode: direct /apps/<id> address shows explanation without mounting an iframe and links back to sessions", async ({
    page,
    isMobile,
  }) => {
    await page.setViewportSize(isMobile ? { width: 390, height: 844 } : { width: 1280, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);
    await expect(page.locator("main")).toBeVisible();
    await page.evaluate(() => {
      window.history.pushState(null, "", "/apps/app-1");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });

    const notice = page.locator('[data-testid="cloud-app-unavailable"]');
    await expect(notice).toBeVisible();
    await expect(notice).toContainText(
      "VS Code opens only in Droppen on the device itself: in the desktop app or at its local address.",
    );
    await expect(page.locator("iframe")).toHaveCount(0);

    await notice.getByRole("link", { name: "back to sessions" }).click();
    await expect(page).toHaveURL(/\/sessions/, { timeout: 10_000 });
  });

  test("local mode: rail + menu still offers vscode", async ({ page, isMobile }) => {
    test.skip(isMobile, "rail + menu is desktop-only");
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto("/?scenario=session-new&lang=en&chrome=0", { waitUntil: "domcontentloaded" });

    const plus = page.locator('nav button[title="new…"]');
    await expect(plus).toBeVisible();
    await plus.click();
    await expect(page.getByRole("menuitem", { name: "vscode" })).toBeVisible();
  });
});
