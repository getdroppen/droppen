import { expect, test } from "@playwright/test";

declare global {
  interface Window {
    __previewMainConnect?: {
      pause(): void;
      release(): void;
      fail(kind: "stale" | "refused" | "offline"): void;
      isWaiting(): boolean;
    };
  }
}

test.describe("screen actions while viewing a second computer", () => {
  test.skip(({ isMobile }) => isMobile, "screens rail and side-by-side tip are desktop-only");

  test("new screen from the side-by-side tip connects to the main computer, prevents double-create, and opens the screen", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });

    const tip = page.locator('[data-testid="side-by-side-tip"]');
    const btn = page.locator('[data-testid="side-by-side-tip-screen"]');
    await expect(tip).toBeVisible();
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    // Pause the mock main-device handshake so the connecting state is deterministic.
    await page.evaluate(() => window.__previewMainConnect?.pause());

    await btn.click();
    await expect(btn).toBeDisabled();
    await expect(btn).toHaveAttribute("aria-busy", "true");
    await expect.poll(() => page.evaluate(() => window.__previewMainConnect?.isWaiting() ?? false)).toBe(true);
    await btn.click({ force: true, timeout: 1_000 }).catch(() => undefined);

    // Release the main-device handshake and verify exactly one new screen is created and opened.
    await page.evaluate(() => window.__previewMainConnect?.release());
    await expect(page).toHaveURL(/\/screens\/[\w-]+/, { timeout: 10_000 });
    await expect(tip).toBeHidden();
    // Existing pre-seeded Workspace + 1 newly created screen = 2 links in the rail.
    await expect(page.locator('nav a[href^="/screens/"]')).toHaveCount(2);
  });

  test("moving to another page while waiting for the main computer keeps the user there and adds the new screen to the rail", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });

    const btn = page.locator('[data-testid="side-by-side-tip-screen"]');
    await expect(btn).toBeVisible();
    await page.evaluate(() => window.__previewMainConnect?.pause());

    await btn.click();
    await expect(btn).toBeDisabled();
    await expect.poll(() => page.evaluate(() => window.__previewMainConnect?.isWaiting() ?? false)).toBe(true);

    // User navigates to Settings while the main computer is still connecting.
    await page.locator('nav a[href*="/settings"]').first().click();
    await expect(page).toHaveURL(/\/settings/, { timeout: 10_000 });

    // Once the main computer finishes connecting, the screen lands in the rail without yanking the user away.
    await page.evaluate(() => window.__previewMainConnect?.release());
    await expect(page.locator('nav a[href^="/screens/"]')).toHaveCount(2, { timeout: 10_000 });
    await expect(page).toHaveURL(/\/settings/);
  });

  test("rail + screen, rename screen, and delete screen connect to the main computer while viewing a second computer", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    const workspaceLink = page.locator('nav a[href="/screens/scr-studio-split"]');
    await expect(workspaceLink).toBeVisible();

    // 1. Rename an existing screen while viewing the second computer.
    await workspaceLink.click({ button: "right" });
    await page.getByRole("menuitem", { name: "rename screen" }).click();
    const input = page.getByPlaceholder("screen title");
    await expect(input).toBeVisible();
    await input.fill("Renamed Desk");
    await page.getByRole("button", { name: "save" }).click();
    await expect(input).toBeHidden({ timeout: 10_000 });
    await expect(workspaceLink).toHaveAttribute("title", /Renamed Desk/);

    // 2. Delete the screen while still viewing the second computer.
    await workspaceLink.click({ button: "right" });
    await page.getByRole("menuitem", { name: /delete Renamed Desk/ }).click();
    await expect(workspaceLink).toBeHidden({ timeout: 10_000 });

    // 3. Create a screen from the rail '+' menu while viewing the second computer.
    await page.locator('nav button[title="new…"]').click();
    await page.getByRole("menuitem", { name: "screen" }).click();
    await expect(page).toHaveURL(/\/screens\/[\w-]+/, { timeout: 10_000 });
  });

  test("when the main computer is offline, creating, renaming, and deleting a screen show a clear message", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer-offline&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    const expected = "Studio Mac keeps your screens and cannot be reached right now. Try again once it is online.";
    const tip = page.locator('[data-testid="side-by-side-tip"]');
    const btn = page.locator('[data-testid="side-by-side-tip-screen"]');
    const errorBar = page.locator('[data-testid="screen-action-error"]');

    // 1. New screen fails clearly and keeps the tip visible.
    await btn.click();
    await expect(errorBar).toBeVisible();
    await expect(errorBar).toContainText(expected);
    await expect(tip).toBeVisible();
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);
    await errorBar.getByRole("button", { name: "dismiss" }).click();
    await expect(errorBar).toBeHidden();

    // 2. Delete screen fails clearly.
    const workspaceLink = page.locator('nav a[href="/screens/scr-studio-split"]');
    await workspaceLink.click({ button: "right" });
    await page.getByRole("menuitem", { name: /delete Workspace/ }).click();
    await expect(errorBar).toBeVisible();
    await expect(errorBar).toContainText(expected);
    await expect(workspaceLink).toBeVisible();

    // 3. Rename screen shows the same readable error inside the dialog (not raw "machine_offline").
    await workspaceLink.click({ button: "right" });
    await page.getByRole("menuitem", { name: "rename screen" }).click();
    const input = page.getByPlaceholder("screen title");
    await input.fill("Blocked Rename");
    await page.getByRole("button", { name: "save" }).click();
    await expect(page.getByRole("dialog")).toContainText(expected);
  });

  test("rail + vscode connects to the main computer while viewing a second computer and opens the app", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    await page.evaluate(() => window.__previewMainConnect?.pause());
    await page.locator('nav button[title="new…"]').click();
    await page.getByRole("menuitem", { name: "vscode" }).click();
    await expect.poll(() => page.evaluate(() => window.__previewMainConnect?.isWaiting() ?? false)).toBe(true);

    await page.evaluate(() => window.__previewMainConnect?.release());
    await expect(page).toHaveURL(/\/apps\/[\w-]+/, { timeout: 10_000 });
    await expect(page.locator('nav a[href^="/apps/"]')).toHaveCount(1);
  });

  test("moving to another page while waiting for VS Code keeps the user there and adds VS Code to the rail", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    await page.evaluate(() => window.__previewMainConnect?.pause());
    await page.locator('nav button[title="new…"]').click();
    await page.getByRole("menuitem", { name: "vscode" }).click();
    await expect.poll(() => page.evaluate(() => window.__previewMainConnect?.isWaiting() ?? false)).toBe(true);

    await page.locator('nav a[href*="/settings"]').first().click();
    await expect(page).toHaveURL(/\/settings/, { timeout: 10_000 });

    await page.evaluate(() => window.__previewMainConnect?.release());
    await expect(page.locator('nav a[href^="/apps/"]')).toHaveCount(1, { timeout: 10_000 });
    await expect(page).toHaveURL(/\/settings/);
  });

  test("when the main computer is offline, rail + vscode shows the clear error banner", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer-offline&lang=en&chrome=0", { waitUntil: "domcontentloaded" });
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    const expected = "Studio Mac runs VS Code and cannot be reached right now. Try again once it is online.";
    const errorBar = page.locator('[data-testid="screen-action-error"]');

    await page.locator('nav button[title="new…"]').click();
    await page.getByRole("menuitem", { name: "vscode" }).click();
    await expect(errorBar).toBeVisible();
    await expect(errorBar).toContainText(expected);
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);
    await errorBar.getByRole("button", { name: "dismiss" }).click();
    await expect(errorBar).toBeHidden();
  });
});
