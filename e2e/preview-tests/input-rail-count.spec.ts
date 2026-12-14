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
  count: { left: number; right: number; top: number; height: number; fontSize: number } | null;
  /** Ancestors that clip and cut into the count. */
  clippedBy: string[];
  /** What is on top at the count's two ends, where that is not the count. */
  covered: string[];
  /** Points past the rail where the pointer lands on the cap. */
  capOutside: string[];
  dotCentres: number[];
}

async function capGeometry(page: Page, withCount: boolean): Promise<CapGeometry> {
  return page.evaluate((withCount) => {
    const rail = document.querySelector<HTMLElement>("nav[data-input-rail]")!;
    const r = rail.getBoundingClientRect();
    const dotCentres = [...rail.querySelectorAll<HTMLElement>('[data-shape="dot"]')].map((dot) => {
      const d = dot.getBoundingClientRect();
      return d.left + d.width / 2;
    });
    const clippedBy: string[] = [];
    const covered: string[] = [];
    const capOutside: string[] = [];
    if (!withCount) return { rail: { left: r.left, right: r.right }, count: null, clippedBy, covered, capOutside, dotCentres };
    const count = rail.querySelector<HTMLElement>('[data-input-cap="up"] > span')!;
    const c = count.getBoundingClientRect();
    for (let el = count.parentElement; el; el = el.parentElement) {
      const style = getComputedStyle(el);
      const box = el.getBoundingClientRect();
      const cutsX = style.overflowX !== "visible" && (c.left < box.left - 0.5 || c.right > box.right + 0.5);
      const cutsY = style.overflowY !== "visible" && (c.top < box.top - 0.5 || c.bottom > box.bottom + 0.5);
      if (cutsX || cutsY) clippedBy.push(`${el.tagName.toLowerCase()}.${el.className}`);
    }
    if (c.left < 0 || c.right > window.innerWidth) clippedBy.push("viewport");
    // Past the rail the pointer still reaches what is under the count.
    const y = c.top + c.height / 2;
    const cap = count.parentElement!;
    for (const x of [c.left + 0.5, c.right - 0.5].filter((x) => x < r.left || x > r.right)) {
      const hit = document.elementFromPoint(x, y);
      if (hit && cap.contains(hit)) capOutside.push(x.toFixed(1));
    }
    // The count takes no pointer; hit-test it as it is painted.
    count.style.pointerEvents = "auto";
    for (const x of [c.left + 0.5, c.right - 0.5]) {
      const hit = document.elementFromPoint(x, y);
      if (hit !== count && !count.contains(hit)) covered.push(`${x.toFixed(1)}: ${hit ? `${hit.tagName.toLowerCase()}.${hit.className}` : "nothing"}`);
    }
    count.style.pointerEvents = "";
    return {
      rail: { left: r.left, right: r.right },
      count: { left: c.left, right: c.right, top: c.top, height: c.height, fontSize: parseFloat(getComputedStyle(count).fontSize) },
      clippedBy,
      covered,
      capOutside,
      dotCentres,
    };
  }, withCount);
}

test.describe("desktop: the count of earlier inputs above the rail", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium", "the rail is drawn on a pane at least 480px wide");
  });

  for (const theme of ["light", "dark"] as const) {
    test(`${theme}: one line, centred, whole, and the dots unmoved, from +5 to +999K at ${WIDTHS.join(", ")}px`, async ({ page }) => {
      test.setTimeout(180_000);
      const url = (extra: string) => `/test/playwright/input-rail-preview.html?lang=en&theme=${theme}${extra}&route=${encodeURIComponent(PERSON)}`;
      const dots = page.locator("nav[data-input-rail] [data-input-dot]:not([aria-disabled])");
      // Tall enough for all 60 dots under a count, so it counts exactly N.
      const at = async (width: number) => {
        await page.setViewportSize({ width, height: 1200 });
        await expect(dots).toHaveCount(60);
        await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      };

      // The dots' centres with no count above them.
      const plain = new Map<number, string[]>();
      await page.setViewportSize({ width: WIDTHS[0]!, height: 1200 });
      await page.goto(url(""));
      for (const width of WIDTHS) {
        await at(width);
        plain.set(width, (await capGeometry(page, false)).dotCentres.map((x) => x.toFixed(1)));
      }

      for (const [n, shown, exact] of COUNTS) {
        await page.setViewportSize({ width: WIDTHS[0]!, height: 1200 });
        await page.goto(url(`&earlier=${n}`));
        const up = page.locator('[data-input-cap="up"]');
        await expect(up).toHaveText(shown);
        // The exact number stays in the title and the label.
        await expect(up).toHaveAttribute("title", `${exact} earlier inputs`);
        await expect(up).toHaveAttribute("aria-label", `${exact} earlier inputs`);

        for (const width of WIDTHS) {
          await at(width);
          const g = await capGeometry(page, true);
          const c = g.count!;
          const where = `${theme} ${width}px ${shown}`;
          const railCentre = (g.rail.left + g.rail.right) / 2;
          console.log(
            `${where}: count ${(c.right - c.left).toFixed(1)}px wide on a ${(g.rail.right - g.rail.left).toFixed(0)}px rail, ` +
              `${Math.max(0, g.rail.left - c.left).toFixed(1)}px past the left, ${Math.max(0, c.right - g.rail.right).toFixed(1)}px past the right`,
          );
          expect(c.height, `${where}: one line tall`).toBeLessThan(c.fontSize * 1.5);
          expect(Math.abs((c.left + c.right) / 2 - railCentre), `${where}: centred on the rail`).toBeLessThanOrEqual(0.5);
          expect(g.clippedBy, `${where}: nothing clips it`).toEqual([]);
          expect(g.covered, `${where}: nothing covers it`).toEqual([]);
          expect(g.capOutside, `${where}: the cap takes the pointer only on the rail`).toEqual([]);
          for (const centre of g.dotCentres) expect(Math.abs(centre - railCentre), `${where}: dots on the rail's axis`).toBeLessThanOrEqual(0.5);
          expect(g.dotCentres.map((x) => x.toFixed(1)), `${where}: dots where they are without a count`).toEqual(plain.get(width));

          if (SHOT_DIR) {
            const clip = { x: Math.max(0, g.rail.left - 40), y: Math.max(0, c.top - 60), width: 240, height: 200 };
            await page.screenshot({ path: `${SHOT_DIR}/count-${n}-${theme}-${width}.png`, clip });
          }
        }
      }
    });
  }
});
