import { expect, test } from "@playwright/test";

test.describe("screen actions while viewing a second computer", () => {
  test.skip(({ isMobile }) => isMobile, "screens rail and side-by-side tip are desktop-only");

  test("new screen from the side-by-side tip connects to the main computer, prevents double-create, and opens the screen", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&chrome=0", { waitUntil: "domcontentloaded" });

    const tip = page.locator('[data-testid="side-by-side-tip"]');
    const btn = page.locator('[data-testid="side-by-side-tip-screen"]');
    await expect(tip).toBeVisible();
    await expect(page).toHaveURL(/\/m\/m-workstation-linux\//);

    // Click once and try clicking again immediately while connecting to the main device.
    await btn.click();
    await expect(btn).toBeDisabled();
    await expect(btn).toHaveAttribute("aria-busy", "true");
    await btn.click({ force: true }).catch(() => undefined);

    // Once the main device comes live, exactly one new screen is created and opened.
    await expect(page).toHaveURL(/\/screens\/[\w-]+/, { timeout: 10_000 });
    await expect(tip).toBeHidden();
    // Existing pre-seeded Workspace + 1 newly created screen = 2 links in the rail.
    await expect(page.locator('nav a[href^="/screens/"]')).toHaveCount(2);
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
});
