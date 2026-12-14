import { expect, test, type Page } from "@playwright/test";

// The count above the rail of a session's inputs (`▲ +N`), rendered for real
// at the desktop widths the rail is drawn at: one line, centred on the 16px
// gutter, nothing clipping or covering it, and the dots where they were.
// `?earlier=N` puts N inputs before the 60 the synthetic session lists
// (`web/test/playwright/input-rail-entry.tsx`).

const SHOT_DIR = process.env.RAIL_SHOT_DIR ?? "";
const PERSON = "/sessions/claude/sess-rail-person";

const COUNTS: [number, string, string][] = [
  [5, "+5", "5"],
  [999, "+999", "999"],
  [1000, "+1K", "1,000"],
  [1049, "+1K", "1,049"],
  [12_345, "+12K", "12,345"],
  [999_999, "+999K", "999,999"],
];

const WIDTHS = [1225, 1280, 1440];

interface CapGeometry {
  rail: { left: number; right: number };
  count: { left: number; right: number; top: number; height: number; lines: number; fontSize: number };
  /** Ancestors that clip and cut into the count. */
  clippedBy: string[];
  /** Whether the count is what is on top at its left and right ends. */
  onTop: boolean;
  dotCentres: number[];
}

async function capGeometry(page: Page): Promise<CapGeometry> {
  return page.evaluate(() => {
    const rail = document.querySelector<HTMLElement>("nav[data-input-rail]")!;
    const count = rail.querySelector<HTMLElement>('[data-input-cap="up"] > span')!;
    const r = rail.getBoundingClientRect();
    const c = count.getBoundingClientRect();
    const clippedBy: string[] = [];
    for (let el = count.parentElement; el; el = el.parentElement) {
      const style = getComputedStyle(el);
      const box = el.getBoundingClientRect();
      const clipsX = style.overflowX !== "visible";
      const clipsY = style.overflowY !== "visible";
      if ((clipsX && (c.left < box.left - 0.5 || c.right > box.right + 0.5)) || (clipsY && (c.top < box.top - 0.5 || c.bottom > box.bottom + 0.5))) {
        clippedBy.push(`${el.tagName.toLowerCase()}.${el.className}`);
      }
    }
    if (c.left < 0 || c.right > window.innerWidth) clippedBy.push("viewport");
    const y = c.top + c.height / 2;
    const onTop = [c.left + 0.5, c.right - 0.5].every((x) => {
      const hit = document.elementFromPoint(x, y);
      return hit === count || count.contains(hit);
    });
    const dotCentres = [...rail.querySelectorAll<HTMLElement>('[data-shape="dot"]')].map((dot) => {
      const d = dot.getBoundingClientRect();
      return d.left + d.width / 2;
    });
    return {
      rail: { left: r.left, right: r.right },
      count: { left: c.left, right: c.right, top: c.top, height: c.height, lines: count.getClientRects().length, fontSize: parseFloat(getComputedStyle(count).fontSize) },
      clippedBy,
      onTop,
      dotCentres,
    };
  });
}

test.describe("desktop: the count of earlier inputs above the rail", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium", "the rail is drawn on a pane at least 480px wide");
  });

  for (const theme of ["light", "dark"] as const) {
    for (const width of WIDTHS) {
      test(`${theme}, ${width}px: one line, centred, whole, and the dots unmoved, from +5 to +999K`, async ({ page }) => {
        // Tall enough for all 60 dots under a count, so it counts exactly N.
        await page.setViewportSize({ width, height: 1200 });
        // The dots' centres with no count above them.
        await page.goto(`/test/playwright/input-rail-preview.html?lang=en&theme=${theme}&route=${encodeURIComponent(PERSON)}`);
        const dots = page.locator("nav[data-input-rail] [data-input-dot]:not([aria-disabled])");
        await expect(dots).toHaveCount(60);
        const plain = await page.evaluate(() =>
          [...document.querySelectorAll<HTMLElement>('nav[data-input-rail] [data-shape="dot"]')].map((dot) => {
            const d = dot.getBoundingClientRect();
            return d.left + d.width / 2;
          }),
        );

        for (const [n, shown, exact] of COUNTS) {
          await page.goto(
            `/test/playwright/input-rail-preview.html?lang=en&theme=${theme}&earlier=${n}&route=${encodeURIComponent(PERSON)}`,
          );
          await expect(dots).toHaveCount(60);
          const up = page.locator('[data-input-cap="up"]');
          await expect(up).toHaveText(shown);
          // The exact number stays in the title and the label.
          await expect(up).toHaveAttribute("title", `${exact} earlier inputs`);
          await expect(up).toHaveAttribute("aria-label", `${exact} earlier inputs`);

          const g = await capGeometry(page);
          const where = `${theme} ${width}px ${shown}`;
          const railCentre = (g.rail.left + g.rail.right) / 2;
          const countWidth = g.count.right - g.count.left;
          console.log(
            `${where}: count ${countWidth.toFixed(1)}px wide on a ${(g.rail.right - g.rail.left).toFixed(0)}px rail, ` +
              `${Math.max(0, g.rail.left - g.count.left).toFixed(1)}px past the left, ${Math.max(0, g.count.right - g.rail.right).toFixed(1)}px past the right`,
          );
          expect(g.count.lines, `${where}: one line`).toBe(1);
          expect(g.count.height, `${where}: one line tall`).toBeLessThan(g.count.fontSize * 1.5);
          expect(Math.abs((g.count.left + g.count.right) / 2 - railCentre), `${where}: centred on the rail`).toBeLessThanOrEqual(0.5);
          expect(g.clippedBy, `${where}: nothing clips it`).toEqual([]);
          expect(g.onTop, `${where}: nothing covers it`).toBe(true);
          for (const centre of g.dotCentres) expect(Math.abs(centre - railCentre), `${where}: dots on the rail's axis`).toBeLessThanOrEqual(0.5);
          expect(g.dotCentres.map((x) => x.toFixed(1)), `${where}: dots where they are without a count`).toEqual(plain.map((x) => x.toFixed(1)));

          if (SHOT_DIR) {
            const clip = { x: Math.max(0, g.rail.left - 40), y: Math.max(0, g.count.top - 60), width: 240, height: 200 };
            await page.screenshot({ path: `${SHOT_DIR}/count-${n}-${theme}-${width}.png`, clip });
          }
        }
      });
    }
  }
});
