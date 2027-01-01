import { expect, test } from "@playwright/test";

const VIEWPORT_WIDTHS = [1440, 1024, 860, 768, 390, 320] as const;
const LOCALES = [
  { lang: "en", locale: "en-US", longDatePattern: /↻ 10d · Dec 28, 12:35 PM/ },
  { lang: "zh-CN", locale: "zh-CN", longDatePattern: /↻ 10d · 12月28日.*12:35/ },
  { lang: "ja", locale: "ja-JP", longDatePattern: /↻ 10d · 12月28日.*12:35/ },
] as const;

const CLOCK_CASES = [
  // Single-digit days + single-digit day-of-month (e.g. `8d · Jun 9, 09:05 AM`).
  { name: "short-date", fixedIso: "2026-06-01T05:05:00Z", assertLongest: false },
  // Longest realistic form: 2-digit days + 2-digit day + 2-digit hour (`10d · Dec 28, 12:35 PM` / `12月28日 12:35`).
  { name: "longest-date", fixedIso: "2026-12-18T08:35:00Z", assertLongest: true },
] as const;

test.describe("Settings account quota bar layout", () => {
  test.use({ viewport: { width: 1440, height: 1000 } });

  for (const clockCase of CLOCK_CASES) {
    for (const { lang, locale, longDatePattern } of LOCALES) {
      test(`keeps every quota label untruncated with >=12px rail clearance across widths (${clockCase.name}, ${lang})`, async ({
        browser,
        baseURL,
      }) => {
        const context = await browser.newContext({
          viewport: { width: 1440, height: 1000 },
          locale,
          timezoneId: "UTC",
        });
        const page = await context.newPage();

        try {
          await page.clock.setFixedTime(new Date(clockCase.fixedIso));
          await page.goto(
            `${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`,
            { waitUntil: "networkidle" },
          );
          await page.evaluate(() => document.fonts.ready);
          await expect(page.locator('[data-account-row="acct-agy-full"] [data-account-quota]')).toBeVisible();
          await expect(page.locator('[data-account-row="acct-claude-fable"] [data-account-quota]')).toBeVisible();
          await expect(page.locator('[data-account-row="acct-claude-long-date"] [data-account-quota]')).toBeVisible();
          await expect(page.locator('[data-account-row="acct-agy-long-date"] [data-account-quota]')).toBeVisible();

          if (clockCase.assertLongest) {
            await expect(
              page.locator('[data-account-row="acct-claude-long-date"] [data-quota-window="weekly (Fable)"] [data-quota-reset]'),
            ).toHaveText(longDatePattern);
            await expect(
              page.locator('[data-account-row="acct-agy-long-date"] [data-quota-window="weekly (Claude & GPT)"] [data-quota-reset]'),
            ).toHaveText(longDatePattern);
            await expect(
              page.locator('[data-account-row="acct-agy-long-date"] [data-quota-window="weekly (Gemini)"] [data-quota-reset]'),
            ).toHaveText(longDatePattern);
          }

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

            expect(measured.docOverflow, `no horizontal overflow at ${width}px (${clockCase.name}, ${lang})`).toBeLessThanOrEqual(1);
            expect(measured.rows.length, `expected 8 quota rows at ${width}px (${clockCase.name}, ${lang})`).toBe(8);

            // At 1440px desktop 5-column layout, verify both Antigravity and long-date Claude rows are measured against the right rail.
            if (width === 1440) {
              for (const desktopId of ["acct-claude-fable", "acct-agy-full", "acct-claude-long-date", "acct-agy-long-date"]) {
                const target = measured.rows.find((r) => r.id === desktopId);
                expect(target?.rightRailLeft, `${desktopId} must render beside the 5-col right rail at 1440px (${lang})`).not.toBeNull();
              }
            }

            for (const row of measured.rows) {
              expect(
                row.quotaOverflow,
                `${row.id} quota container must not overflow at ${width}px (${clockCase.name}, ${lang})`,
              ).toBeLessThanOrEqual(1);
              expect(row.labels.length, `${row.id} must render quota labels`).toBeGreaterThan(0);

              for (const label of row.labels) {
                expect(
                  label.scrollW,
                  `${row.id} label "${label.text}" must not truncate at ${width}px (${clockCase.name}, ${lang})`,
                ).toBeLessThanOrEqual(label.clientW + 0.5);
              }

              for (const reset of row.resets) {
                expect(
                  reset.scrollW,
                  `${row.id} reset "${reset.text}" must not truncate at ${width}px (${clockCase.name}, ${lang})`,
                ).toBeLessThanOrEqual(reset.clientW + 0.5);
                if (reset.gapToRightRail !== null) {
                  expect(
                    reset.gapToRightRail,
                    `${row.id} reset "${reset.text}" must keep >=12px clearance from right rail at ${width}px (${clockCase.name}, ${lang})`,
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
  }

  test("groups multi-model Antigravity rows, keeps model-first SR order, aligns flat rows, and preserves stale dimming and signal colors", async ({
    browser,
    baseURL,
  }) => {
    const context = await browser.newContext({
      viewport: { width: 1440, height: 1000 },
      locale: "en-US",
      timezoneId: "UTC",
    });
    const page = await context.newPage();
    try {
      await page.clock.setFixedTime(new Date("2026-12-18T08:35:00Z"));
      await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=en&chrome=0`, {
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

      // Screen-reader text order on grouped rows: model -> period -> percentage -> reset.
      const srText = await page
        .locator('[data-account-row="acct-agy-long-date"] [data-quota-window="weekly (Gemini)"]')
        .evaluate((el) => (el.textContent ?? "").replace(/\s+/g, " ").trim());
      expect(srText).toMatch(/^Gemini weekly\s*40%\s*↻ 10d · Dec 28, 12:35 PM$/);
    } finally {
      await context.close();
    }
  });
});
