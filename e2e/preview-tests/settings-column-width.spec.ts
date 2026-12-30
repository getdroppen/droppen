import { expect, test, type Page } from "@playwright/test";

const VIEWPORT_WIDTHS = [2560, 1920, 1440, 1280, 1024, 860, 768, 390, 320] as const;

const SETTINGS_CATEGORIES = [
  { id: "general", scenario: "settings-general", route: "/settings?section=general", wait: '[aria-label="font size"]' },
  { id: "accounts", scenario: "accounts-quota-layout", route: "/settings?section=accounts", wait: "[data-account-list]" },
  { id: "mcp", scenario: "settings-mcp", route: "/settings?section=mcp", wait: "[data-mcp-section]" },
  { id: "voice", scenario: "settings-voice", route: "/settings?section=voice", wait: "[data-voice-section]" },
  { id: "access", scenario: "settings-access", route: "/settings?section=access", wait: '[data-testid="droppen-section"]' },
  { id: "scheduled tasks", scenario: "settings-schedules", route: "/settings?section=scheduled%20tasks", wait: "[data-schedules-list]" },
] as const;

const LOCALES = [
  { lang: "en", locale: "en-US" },
  { lang: "zh-CN", locale: "zh-CN" },
  { lang: "zh-TW", locale: "zh-TW" },
  { lang: "ja", locale: "ja-JP" },
] as const;

interface ColumnMeasurement {
  availWidth: number;
  colWidth: number;
  colLeft: number;
  colRight: number;
  docOverflow: number;
  pageOverflow: number;
}

async function measureColumn(page: Page): Promise<ColumnMeasurement> {
  return page.evaluate(() => {
    const pageEl = document.querySelector("[data-settings-page]") as HTMLElement | null;
    const colEl = document.querySelector("[data-settings-column]") as HTMLElement | null;
    if (!pageEl || !colEl) throw new Error("Missing [data-settings-page] or [data-settings-column]");
    const ps = getComputedStyle(pageEl);
    const availWidth = pageEl.clientWidth - parseFloat(ps.paddingLeft) - parseFloat(ps.paddingRight);
    const rect = colEl.getBoundingClientRect();
    return {
      availWidth: +availWidth.toFixed(1),
      colWidth: +rect.width.toFixed(1),
      colLeft: +rect.left.toFixed(1),
      colRight: +rect.right.toFixed(1),
      docOverflow: document.documentElement.scrollWidth - window.innerWidth,
      pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
    };
  });
}

test.describe("Settings 60rem content column and path wrapping", () => {
  test("all settings categories share a 60rem (960px) column with consistent edges and zero overflow across widths", async ({
    browser,
    baseURL,
    isMobile,
  }) => {
    test.skip(isMobile, "exercises full desktop-to-mobile width matrix in one context");
    const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, locale: "en-US" });
    const page = await context.newPage();

    try {
      const byWidth = new Map<number, Array<{ id: string } & ColumnMeasurement>>();

      for (const cat of SETTINGS_CATEGORIES) {
        await page.setViewportSize({ width: 1920, height: 1080 });
        await page.goto(`${baseURL}${cat.route}&scenario=${cat.scenario}&theme=light&lang=en&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator(cat.wait)).toBeVisible();

        for (const width of VIEWPORT_WIDTHS) {
          await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
          await page.waitForTimeout(60);
          const m = await measureColumn(page);
          const expectedWidth = Math.min(m.availWidth, 960);
          expect(
            Math.abs(m.colWidth - expectedWidth),
            `${cat.id} at ${width}px: expected colWidth=${expectedWidth}, got ${m.colWidth} (avail=${m.availWidth})`,
          ).toBeLessThanOrEqual(1.5);
          expect(m.docOverflow, `${cat.id} at ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(m.pageOverflow, `${cat.id} at ${width}px pageOverflow`).toBeLessThanOrEqual(1);

          // At <=1024px with the settings sidebar (or mobile), available width is below 768px,
          // so the layout geometry matches the previous 48rem column verbatim.
          if (width <= 1024) {
            expect(m.availWidth, `${cat.id} at ${width}px should fill available width (< 768)`).toBeLessThan(768);
            expect(Math.abs(m.colWidth - m.availWidth), `${cat.id} at ${width}px fills available width`).toBeLessThanOrEqual(1.5);
          }

          const bucket = byWidth.get(width) ?? [];
          bucket.push({ id: cat.id, ...m });
          byWidth.set(width, bucket);
        }
      }

      // Every category at the same viewport width shares identical left and right column edges.
      for (const [width, entries] of byWidth.entries()) {
        const lefts = entries.map((e) => e.colLeft);
        const rights = entries.map((e) => e.colRight);
        expect(Math.max(...lefts) - Math.min(...lefts), `left edge spread at ${width}px`).toBeLessThanOrEqual(1.5);
        expect(Math.max(...rights) - Math.min(...rights), `right edge spread at ${width}px`).toBeLessThanOrEqual(1.5);
      }

      // Updates page and schedule editor share the same 60rem cap with zero overflow.
      for (const extra of [
        { name: "updates", url: `${baseURL}/updates?scenario=desktop-updates&theme=light&lang=en&chrome=0`, wait: '[data-testid="updates-state"]' },
        { name: "schedule-editor", url: `${baseURL}/settings?section=scheduled%20tasks&schedule=new&scenario=settings-schedules&theme=light&lang=en&chrome=0`, wait: "[data-schedule-editor]" },
      ]) {
        await page.setViewportSize({ width: 1920, height: 1080 });
        await page.goto(extra.url, { waitUntil: "networkidle" });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator(extra.wait)).toBeVisible();
        for (const width of VIEWPORT_WIDTHS) {
          await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
          await page.waitForTimeout(60);
          const m = await measureColumn(page);
          const expectedWidth = Math.min(m.availWidth, 960);
          expect(
            Math.abs(m.colWidth - expectedWidth),
            `${extra.name} at ${width}px: expected ${expectedWidth}, got ${m.colWidth}`,
          ).toBeLessThanOrEqual(1.5);
          expect(m.docOverflow, `${extra.name} at ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(m.pageOverflow, `${extra.name} at ${width}px pageOverflow`).toBeLessThanOrEqual(1);
        }
      }
    } finally {
      await context.close();
    }
  });

  test("managed config dir path wraps only after slashes and copies verbatim across all 4 locales at 1920 and 390", async ({
    browser,
    baseURL,
    isMobile,
  }) => {
    test.skip(isMobile, "tests both 1920 and 390 viewports explicitly");

    for (const { lang, locale } of LOCALES) {
      const context = await browser.newContext({ viewport: { width: 1920, height: 1000 }, locale });
      const page = await context.newPage();

      try {
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        const pathLocator = page.locator("[data-managed-dir-path]");
        await expect(pathLocator).toBeVisible();

        for (const width of [1920, 390] as const) {
          await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
          await page.waitForTimeout(60);

          const check = await page.evaluate(() => {
            const pathEl = document.querySelector("[data-managed-dir-path]") as HTMLElement | null;
            if (!pathEl) throw new Error("Missing [data-managed-dir-path]");
            const fullText = pathEl.textContent ?? "";

            // Walk every character to find exact visual lines.
            const walker = document.createTreeWalker(pathEl, NodeFilter.SHOW_TEXT);
            const lines: Array<{ top: number; text: string }> = [];
            let node: Text | null;
            while ((node = walker.nextNode() as Text | null)) {
              const value = node.nodeValue ?? "";
              for (let i = 0; i < value.length; i++) {
                const range = document.createRange();
                range.setStart(node, i);
                range.setEnd(node, i + 1);
                const rect = range.getBoundingClientRect();
                const top = Math.round(rect.top);
                const prev = lines[lines.length - 1];
                if (!prev || Math.abs(prev.top - top) > 3) {
                  lines.push({ top, text: value[i]! });
                } else {
                  prev.text += value[i]!;
                }
              }
            }

            // Verify selecting the path produces exact character-for-character text.
            const sel = window.getSelection()!;
            const selRange = document.createRange();
            selRange.selectNodeContents(pathEl);
            sel.removeAllRanges();
            sel.addRange(selRange);
            const selected = sel.toString();
            sel.removeAllRanges();

            return {
              fullText,
              selected,
              lines: lines.map((l) => l.text),
              overflow: document.documentElement.scrollWidth - window.innerWidth,
            };
          });

          expect(check.selected, `${lang} @ ${width}px selection copy must equal path verbatim`).toBe(check.fullText);
          expect(check.lines.join(""), `${lang} @ ${width}px lines reconstruct path`).toBe(check.fullText);
          expect(check.overflow, `${lang} @ ${width}px no horizontal overflow`).toBeLessThanOrEqual(1);
          // Every non-final visual line must end with `/`.
          for (let i = 0; i < check.lines.length - 1; i++) {
            expect(
              check.lines[i]!.endsWith("/"),
              `${lang} @ ${width}px line ${i} broke mid-segment: ${JSON.stringify(check.lines)}`,
            ).toBe(true);
          }

          // Also constrain the note box to 160px on mobile to force multi-line wrapping
          // of the real rendered <BreakablePath>, verifying every forced break stays after `/`
          // and selection copy remains verbatim.
          if (width === 390) {
            const forced = await page.evaluate(() => {
              const note = document.querySelector("[data-managed-dir-note]") as HTMLElement | null;
              const pathEl = document.querySelector("[data-managed-dir-path]") as HTMLElement | null;
              if (!note || !pathEl) throw new Error("Missing managed dir elements");
              const prevMaxW = note.style.maxWidth;
              note.style.maxWidth = "160px";
              const fullText = pathEl.textContent ?? "";
              const walker = document.createTreeWalker(pathEl, NodeFilter.SHOW_TEXT);
              const lines: Array<{ top: number; text: string }> = [];
              let node: Text | null;
              while ((node = walker.nextNode() as Text | null)) {
                const value = node.nodeValue ?? "";
                for (let i = 0; i < value.length; i++) {
                  const range = document.createRange();
                  range.setStart(node, i);
                  range.setEnd(node, i + 1);
                  const rect = range.getBoundingClientRect();
                  const top = Math.round(rect.top);
                  const prev = lines[lines.length - 1];
                  if (!prev || Math.abs(prev.top - top) > 3) {
                    lines.push({ top, text: value[i]! });
                  } else {
                    prev.text += value[i]!;
                  }
                }
              }
              const sel = window.getSelection()!;
              const selRange = document.createRange();
              selRange.selectNodeContents(pathEl);
              sel.removeAllRanges();
              sel.addRange(selRange);
              const selected = sel.toString();
              sel.removeAllRanges();
              note.style.maxWidth = prevMaxW;
              return { fullText, selected, lines: lines.map((l) => l.text) };
            });

            expect(forced.lines.length, `${lang} forced narrow container should wrap onto >=2 lines`).toBeGreaterThanOrEqual(2);
            expect(forced.selected, `${lang} forced wrap selection matches verbatim`).toBe(forced.fullText);
            for (let i = 0; i < forced.lines.length - 1; i++) {
              expect(
                forced.lines[i]!.endsWith("/"),
                `${lang} forced wrap line ${i} broke mid-segment: ${JSON.stringify(forced.lines)}`,
              ).toBe(true);
            }
          }
        }
      } finally {
        await context.close();
      }
    }
  });
});
