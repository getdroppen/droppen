import { expect, test } from "@playwright/test";

const VIEWPORT_WIDTHS = [1440, 1024, 860, 768, 390, 320] as const;
const LOCALES = [
  { lang: "en", locale: "en-US" },
  { lang: "zh-CN", locale: "zh-CN" },
  { lang: "ja", locale: "ja-JP" },
] as const;

test.describe("Settings account quota bar layout", () => {
  test.use({ viewport: { width: 1440, height: 1000 } });

  for (const { lang, locale } of LOCALES) {
    test(`keeps every quota label untruncated with >=12px rail clearance across widths (${lang})`, async ({
      browser,
      baseURL,
    }) => {
      const context = await browser.newContext({
        viewport: { width: 1440, height: 1000 },
        locale,
      });
      const page = await context.newPage();

      try {
        await page.goto(
          `${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`,
          { waitUntil: "networkidle" },
        );
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator('[data-account-row="acct-agy-full"] [data-account-quota]')).toBeVisible();
        await expect(page.locator('[data-account-row="acct-claude-fable"] [data-account-quota]')).toBeVisible();

        for (const width of VIEWPORT_WIDTHS) {
          await page.setViewportSize({ width, height: 1000 });
          await page.waitForTimeout(80);

          const measured = await page.evaluate(() => {
            const docOverflow = document.documentElement.scrollWidth - window.innerWidth;
            const rows = [...document.querySelectorAll("[data-account-row]")].map((row) => {
              const id = row.getAttribute("data-account-row") ?? "";
              const quota = row.querySelector("[data-account-quota]");
              if (!quota) return null;
              const quotaRect = quota.getBoundingClientRect();
              const rotRect = row.querySelector("[data-account-rotation]")?.getBoundingClientRect() ?? null;
              const actRect = row.querySelector("[data-account-actions]")?.getBoundingClientRect() ?? null;

              // Find right-side controls that share the same vertical band as the quota block (desktop 5-col grid).
              const sideControls = [rotRect, actRect].filter(
                (r): r is DOMRect =>
                  r !== null &&
                  r.width > 0 &&
                  r.height > 0 &&
                  r.bottom > quotaRect.top + 1 &&
                  r.top < quotaRect.bottom - 1,
              );
              const rightRailLeft = sideControls.length > 0 ? Math.min(...sideControls.map((r) => r.left)) : null;

              // Collect every visible label element (new markup or legacy first-child span fallback).
              const taggedLabels = [...quota.querySelectorAll("[data-quota-label], [data-quota-group-title]")];
              const labelEls =
                taggedLabels.length > 0
                  ? taggedLabels
                  : [...quota.querySelectorAll("[data-quota-window]")]
                      .map((w) => w.firstElementChild)
                      .filter((el): el is Element => el !== null);

              const labels = labelEls.map((el) => ({
                text: (el.textContent ?? "").trim(),
                scrollW: el.scrollWidth,
                clientW: el.clientWidth,
              }));

              const resets = [...quota.querySelectorAll("[data-quota-reset]")].map((el) => {
                const r = el.getBoundingClientRect();
                return {
                  text: (el.textContent ?? "").trim(),
                  scrollW: el.scrollWidth,
                  clientW: el.clientWidth,
                  right: r.right,
                  gapToRightRail: rightRailLeft !== null ? rightRailLeft - r.right : null,
                };
              });

              return {
                id,
                quotaOverflow: quota.scrollWidth - quota.clientWidth,
                rightRailLeft,
                labels,
                resets,
              };
            });

            return {
              docOverflow,
              rows: rows.filter((r): r is NonNullable<typeof r> => r !== null),
            };
          });

          expect(measured.docOverflow, `no horizontal overflow at ${width}px (${lang})`).toBeLessThanOrEqual(1);
          expect(measured.rows.length, `expected 6 quota rows at ${width}px (${lang})`).toBe(6);

          for (const row of measured.rows) {
            expect(row.quotaOverflow, `${row.id} quota container must not overflow at ${width}px (${lang})`).toBeLessThanOrEqual(1);
            expect(row.labels.length, `${row.id} must render quota labels`).toBeGreaterThan(0);

            for (const label of row.labels) {
              expect(
                label.scrollW,
                `${row.id} label "${label.text}" must not truncate at ${width}px (${lang})`,
              ).toBeLessThanOrEqual(label.clientW + 0.5);
            }

            for (const reset of row.resets) {
              expect(
                reset.scrollW,
                `${row.id} reset "${reset.text}" must not truncate at ${width}px (${lang})`,
              ).toBeLessThanOrEqual(reset.clientW + 0.5);
              if (reset.gapToRightRail !== null) {
                expect(
                  reset.gapToRightRail,
                  `${row.id} reset "${reset.text}" must keep >=12px clearance from right rail at ${width}px (${lang})`,
                ).toBeGreaterThanOrEqual(12);
              }
            }
          }
        }
      } finally {
        await context.close();
      }
    });
  }

  test("groups multi-model Antigravity rows, aligns flat rows, and preserves stale dimming and signal colors", async ({
    page,
  }) => {
    await page.goto("/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=en&chrome=0", {
      waitUntil: "networkidle",
    });
    await page.evaluate(() => document.fonts.ready);
    await expect(page.locator('[data-account-row="acct-agy-full"] [data-account-quota]')).toHaveAttribute(
      "data-quota-layout",
      "grouped",
    );
    await expect(page.locator('[data-account-row="acct-claude-fable"] [data-account-quota]')).toHaveAttribute(
      "data-quota-layout",
      "flat",
    );
    await expect(page.locator('[data-account-row="acct-claude-single"] [data-account-quota]')).toHaveAttribute(
      "data-quota-layout",
      "flat",
    );
    await expect(page.locator('[data-account-row="acct-claude-stale"] [data-account-quota]')).toHaveClass(
      /opacity-60/,
    );
    await expect(
      page.locator('[data-account-row="acct-agy-full"] [data-quota-window="weekly (Claude & GPT)"] [data-signal="failed"]'),
    ).toHaveText("0%");
    await expect(
      page.locator('[data-account-row="acct-agy-full"] [data-quota-window="weekly (Gemini)"] [data-signal="warn"]'),
    ).toHaveText("28%");
  });
});
