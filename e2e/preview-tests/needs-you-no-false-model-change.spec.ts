import { expect, test } from "@playwright/test";

const SHOT_PATH = process.env.MODEL_NOTICE_SHOT ?? "";

test.describe("opening a session from needs-you over an offline copy", () => {
  test("does not emit a false model-changed notice once live state arrives", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&theme=light&chrome=0", { waitUntil: "domcontentloaded" });

    // Open "my devices" (/devices) from the top bar.
    const myDevices = page.getByRole("button", { name: /my devices/i }).first();
    await expect(myDevices).toBeVisible({ timeout: 15_000 });
    await myDevices.click();
    await expect(page).toHaveURL(/\/devices/, { timeout: 10_000 });

    // Open the first "needs you" row (Studio Mac — Add rate limiting to the orders API).
    const ledger = page.locator('[data-testid="needs-you-ledger"]');
    await expect(ledger).toBeVisible({ timeout: 10_000 });
    const row = ledger.getByText("Add rate limiting to the orders API").first();
    await expect(row).toBeVisible({ timeout: 10_000 });
    await row.click();

    // Positive control: wait until the live session state and its real account model arrive
    // (while on copy the model picker is absent and the composer says "loading session…";
    // once live, the picker is rendered inside the collapsible composer with the account's model).
    await expect(page.getByPlaceholder(/send a message/i)).toBeVisible({ timeout: 15_000 });
    const modelButton = page.locator('button[aria-label="model"]');
    await expect(modelButton).toBeAttached({ timeout: 15_000 });
    await expect(modelButton).toContainText(/Claude/i, { timeout: 15_000 });
    await expect(modelButton).not.toContainText(/fable/i);

    // Give any late transition effect a beat to settle, then verify no false model-changed notice appeared.
    await page.waitForTimeout(1_000);
    if (SHOT_PATH) {
      await page.screenshot({ path: SHOT_PATH, fullPage: false });
    }
    await expect(page.locator("[data-model-change]")).toHaveCount(0);
    await expect(page.getByText(/Model changed from/i)).toHaveCount(0);
  });
});
