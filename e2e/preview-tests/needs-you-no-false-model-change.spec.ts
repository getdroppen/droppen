import { expect, test } from "@playwright/test";

declare global {
  interface Window {
    __previewMainConnect?: {
      pause(): void;
      release(): void;
      isWaiting(): boolean;
    };
  }
}

test.describe("opening a session from needs-you over an offline copy", () => {
  test("does not emit a false model-changed notice once live state arrives", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/?scenario=cloud-second-computer&lang=en&theme=light&chrome=0", { waitUntil: "domcontentloaded" });

    // Open "my devices" (/devices) from the top bar.
    const myDevices = page.getByRole("button", { name: /my devices/i }).first();
    await expect(myDevices).toBeVisible({ timeout: 15_000 });
    await myDevices.click();
    await expect(page).toHaveURL(/\/devices/, { timeout: 10_000 });

    // Hold the live handshake so the offline-copy phase is observed deterministically
    // before the machine's live session state arrives.
    await page.evaluate(() => window.__previewMainConnect?.pause());

    // Open the first "needs you" row (Studio Mac — Add rate limiting to the orders API).
    const ledger = page.locator('[data-testid="needs-you-ledger"]');
    await expect(ledger).toBeVisible({ timeout: 10_000 });
    const row = ledger.getByText("Add rate limiting to the orders API").first();
    await expect(row).toBeVisible({ timeout: 10_000 });
    await row.click();

    // Assert the offline-copy frame actually appeared first (composer waiting on copy,
    // no model picker rendered yet, live connect paused in flight).
    await expect(page.locator("textarea")).toHaveAttribute("placeholder", /loading session…|read-only copy/i, { timeout: 10_000 });
    await expect(page.locator('button[aria-label="model"]')).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => window.__previewMainConnect?.isWaiting() ?? false)).toBe(true);

    // Release the live handshake and wait for the session's live state and real account model.
    await page.evaluate(() => window.__previewMainConnect?.release());

    await expect(page.getByPlaceholder(/send a message/i)).toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("button", { name: /Work Pro/i })).toBeVisible({ timeout: 15_000 });
    const modelButton = page.locator('button[aria-label="model"]');
    await expect(modelButton).toBeAttached({ timeout: 15_000 });
    await expect(modelButton).toContainText(/Claude Sonnet 4\.6/i, { timeout: 15_000 });
    await expect(modelButton).not.toContainText(/fable/i);
    await expect(page.locator('button[aria-label="effort"]')).toBeAttached({ timeout: 10_000 });

    // Let the post-commit React effects from the live model render flush cleanly.
    await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));

    await expect(page.locator("[data-model-change]")).toHaveCount(0);
    await expect(page.getByText(/Model changed from/i)).toHaveCount(0);
  });
});
