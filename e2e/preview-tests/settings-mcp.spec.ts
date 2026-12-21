import { expect, test, type Page } from "@playwright/test";

const category = (page: Page, section: string) => page.locator(`[data-settings-section="${section}"]:visible`);
const heading = (page: Page) => page.locator("#provider-heading-mcp");

for (const search of ["section=mcp", "section=accounts&provider=mcp", "provider=mcp"]) {
  test(`MCP settings retain the active category across history and reload · ${search}`, async ({ page }) => {
    await page.goto(`/settings?${search}&scenario=settings-mcp&lang=en&chrome=0`);
    await expect(heading(page)).toHaveText("MCP servers");
    if (search.includes("provider=mcp")) await expect(heading(page)).toBeFocused();
    await expect(page.locator("[data-agents-header]")).toHaveCount(0);
    const mcp = category(page, "mcp");
    await expect(mcp).toBeInViewport({ ratio: 0.95 });
    await expect(mcp).toHaveText("MCP servers");
    await expect(mcp.locator("svg")).toHaveCount(0);
    const ids = await page.locator("[data-settings-section]:visible").evaluateAll(
      (buttons) => buttons.map((button) => button.getAttribute("data-settings-section")),
    );
    expect(ids.slice(0, 4)).toEqual(["general", "accounts", "mcp", "voice"]);
    await category(page, "accounts").click();
    await expect(page.locator("[data-agents-header]")).toBeVisible();
    await expect(page.locator("[data-mcp-section]")).toHaveCount(0);
    expect(new URL(page.url()).searchParams.has("provider")).toBe(false);
    await page.goBack();
    await expect(heading(page)).toBeVisible();
    await page.goForward();
    await expect(page.locator("[data-agents-header]")).toBeVisible();
    await mcp.click();
    await expect(page).toHaveURL(/\/settings\?section=mcp$/);
    await page.reload();
    await expect(heading(page)).toBeVisible();
  });
}

test("MCP settings follow the selected cloud device", async ({ page }) => {
  await page.goto("/settings?section=accounts&provider=mcp&scenario=cloud-devices&lang=en&chrome=0");
  await page.getByTestId("open-m-studio-mac").click();
  await expect(heading(page)).toBeVisible();
  await expect(category(page, "plugins")).toHaveCount(0);
  const picker = page.locator('aside [data-testid="device-picker"]:visible, header [data-testid="device-picker"]:visible');
  await picker.click();
  await page.locator('[data-testid="device-picker-list"] [data-device="m-workstation-linux"]').click();
  await expect(page).toHaveURL(/\/m\/m-workstation-linux\/settings\?section=mcp$/);
  await expect(heading(page)).toBeVisible();
  await expect(picker).toHaveAttribute("data-device", "m-workstation-linux");
  await page.goBack();
  await expect(heading(page)).toBeVisible();
  await expect(picker).toHaveAttribute("data-device", "m-studio-mac");
});

test("MCP row dialogs return focus to the menu or Add after deletion", async ({ page }) => {
  await page.goto("/?scenario=settings-mcp&lang=en&chrome=0");
  const menu = page.locator('[data-mcp-menu="example-docs"]');
  await menu.click();
  await page.locator('[data-mcp-edit="example-docs"]').click();
  await expect(page.locator("[data-mcp-modal=edit]")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeFocused();
  await menu.click();
  await page.locator('[data-mcp-delete="example-docs"]').click();
  await page.locator("[data-mcp-confirm-delete]").click();
  await expect(menu).toHaveCount(0);
  await expect(page.locator("[data-mcp-add]")).toBeFocused();
});
