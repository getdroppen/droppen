import { expect, test, type Page } from "@playwright/test";

// The count above the rail of a session's inputs (`▲ +N`), rendered for real:
// one line, whole, nothing painted over it, the cap taking the pointer on the
// 16px gutter only, and the dots on the gutter's axis.
// - Beside the session list (1225, 1280 and 1440px) it is centred on the
//   gutter and the dots are where they are without a count.
// - With nothing to the gutter's left — a pane of a split screen, or a 640px
//   window that hides the list — it starts at the gutter's left edge.
// `?earlier=N` puts N inputs before the ones the synthetic sessions list
// (`web/test/playwright/input-rail-entry.tsx`).

const SHOT_DIR = process.env.RAIL_SHOT_DIR ?? "";
const PERSON = "/sessions/claude/sess-rail-person";
const SPLIT = "/screens/scr-rail-split";

const COUNTS: [number, string, string][] = [
  [5, "+5", "5"],
  [999, "+999", "999"],
  [1000, "+1K", "1,000"],
  [1049, "+1K", "1,049"],
  [12_345, "+12K", "12,345"],
  [999_999, "+999K", "999,999"],
  [1_000_000, "+1M", "1,000,000"],
];

const WIDTHS = [1225, 1280, 1440];

interface CapGeometry {
  rail: { left: number; right: number };
  count: { left: number; right: number; top: number; height: number; fontSize: number } | null;
  /** Ancestors that clip and cut into the count. */
  clippedBy: string[];
  /** What is painted over the count's two ends. */
  covered: string[];
  /** Points past the rail where the pointer lands on the cap. */
  capOutside: string[];
  dotCentres: number[];
}

/** The geometry of the `at`-th rail on the page and the count above it. */
async function capGeometry(page: Page, at: number, withCount: boolean): Promise<CapGeometry> {
  return page.evaluate(
    ([at, withCount]) => {
      const rail = document.querySelectorAll<HTMLElement>("nav[data-input-rail]")[at as number]!;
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
      // What is stacked above the count and paints there: a background, a
      // shadow, text of its own or a picture, in its own box. A transparent
      // layer that only takes the pointer (the list's resize handle, the
      // split divider's wider grab area) shows the count through.
      const alpha = (colour: string) => {
        if (colour === "transparent") return 0;
        const slash = colour.match(/\/\s*([\d.]+%?)\s*\)$/);
        if (slash) return slash[1]!.endsWith("%") ? parseFloat(slash[1]!) / 100 : parseFloat(slash[1]!);
        const rgba = colour.match(/^rgba\((?:[^,]+,){3}\s*([\d.]+)\)$/);
        return rgba ? parseFloat(rgba[1]!) : 1;
      };
      const paints = (el: Element, x: number) => {
        const box = el.getBoundingClientRect();
        if (x < box.left || x > box.right || y < box.top || y > box.bottom) return false;
        if (el instanceof SVGElement || ["IMG", "CANVAS", "VIDEO", "IFRAME"].includes(el.tagName)) return true;
        const style = getComputedStyle(el);
        if (alpha(style.backgroundColor) > 0 || style.backgroundImage !== "none" || style.boxShadow !== "none") return true;
        return [...el.childNodes].some((node) => node.nodeType === Node.TEXT_NODE && (node.textContent ?? "").trim() !== "");
      };
      count.style.pointerEvents = "auto";
      for (const x of [c.left + 0.5, c.right - 0.5]) {
        const stack = document.elementsFromPoint(x, y);
        const own = stack.indexOf(count);
        const over = own < 0 ? stack.slice(0, 1) : stack.slice(0, own).filter((el) => !count.contains(el) && paints(el, x));
        for (const el of over) covered.push(`${x.toFixed(1)}: ${el.tagName.toLowerCase()}.${String(el.className)}`);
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
    },
    [at, withCount] as const,
  );
}

/** Two animation frames, for a resize to lay out. */
async function settle(page: Page): Promise<void> {
  await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
}

/** The checks every count passes. */
function expectWhole(g: CapGeometry, where: string, aligned: "centred" | "flush"): void {
  const c = g.count!;
  const railCentre = (g.rail.left + g.rail.right) / 2;
  console.log(
    `${where}: count ${(c.right - c.left).toFixed(1)}px wide on a ${(g.rail.right - g.rail.left).toFixed(0)}px rail, ` +
      `${Math.max(0, g.rail.left - c.left).toFixed(1)}px past the left, ${Math.max(0, c.right - g.rail.right).toFixed(1)}px past the right`,
  );
  expect(c.height, `${where}: one line tall`).toBeLessThan(c.fontSize * 1.5);
  if (aligned === "centred") {
    expect(Math.abs((c.left + c.right) / 2 - railCentre), `${where}: centred on the rail`).toBeLessThanOrEqual(0.5);
  } else {
    expect(Math.abs(c.left - g.rail.left), `${where}: starts at the rail's left edge`).toBeLessThanOrEqual(0.5);
  }
  expect(g.clippedBy, `${where}: nothing clips it`).toEqual([]);
  expect(g.covered, `${where}: nothing covers it`).toEqual([]);
  expect(g.capOutside, `${where}: the cap takes the pointer only on the rail`).toEqual([]);
  for (const centre of g.dotCentres) expect(Math.abs(centre - railCentre), `${where}: dots on the rail's axis`).toBeLessThanOrEqual(0.5);
}

async function shot(page: Page, g: CapGeometry, name: string): Promise<void> {
  if (!SHOT_DIR) return;
  const clip = { x: Math.max(0, g.rail.left - 40), y: Math.max(0, g.count!.top - 60), width: 240, height: 200 };
  await page.screenshot({ path: `${SHOT_DIR}/${name}.png`, clip });
}

test.describe("desktop: the count of earlier inputs above the rail", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium", "the rail is drawn on a pane at least 480px wide");
  });

  for (const theme of ["light", "dark"] as const) {
    const url = (route: string, extra: string) =>
      `/test/playwright/input-rail-preview.html?lang=en&theme=${theme}${extra}&route=${encodeURIComponent(route)}`;

    test(`${theme}: beside the list, one line, centred, whole, and the dots unmoved, from +5 to +1M at ${WIDTHS.join(", ")}px`, async ({ page }) => {
      test.setTimeout(180_000);
      const dots = page.locator("nav[data-input-rail] [data-input-dot]:not([aria-disabled])");
      // Tall enough for all 60 dots under a count, so it counts exactly N.
      const at = async (width: number) => {
        await page.setViewportSize({ width, height: 1200 });
        await expect(dots).toHaveCount(60);
        await settle(page);
      };

      // The dots' centres with no count above them.
      const plain = new Map<number, string[]>();
      await page.setViewportSize({ width: WIDTHS[0]!, height: 1200 });
      await page.goto(url(PERSON, ""));
      for (const width of WIDTHS) {
        await at(width);
        plain.set(width, (await capGeometry(page, 0, false)).dotCentres.map((x) => x.toFixed(1)));
      }

      for (const [n, shown, exact] of COUNTS) {
        await page.setViewportSize({ width: WIDTHS[0]!, height: 1200 });
        await page.goto(url(PERSON, `&earlier=${n}`));
        const up = page.locator('[data-input-cap="up"]');
        await expect(up).toHaveText(shown);
        // The exact number stays in the title and the label.
        await expect(up).toHaveAttribute("title", `${exact} earlier inputs`);
        await expect(up).toHaveAttribute("aria-label", `${exact} earlier inputs`);

        for (const width of WIDTHS) {
          await at(width);
          const g = await capGeometry(page, 0, true);
          const where = `${theme} ${width}px ${shown}`;
          expectWhole(g, where, "centred");
          expect(g.dotCentres.map((x) => x.toFixed(1)), `${where}: dots where they are without a count`).toEqual(plain.get(width));
          await shot(page, g, `count-${n}-${theme}-${width}`);
        }
      }
    });

    test(`${theme}: in the panes of a split screen and in a 640px window, it starts at the rail's left edge, from +5 to +1M`, async ({ page }) => {
      test.setTimeout(180_000);
      for (const [n, shown, exact] of COUNTS) {
        // Both panes of the screen: `person` left, `peer` right of the divider.
        await page.setViewportSize({ width: 1440, height: 1200 });
        await page.goto(url(SPLIT, `&earlier=${n}`));
        const caps = page.locator('[data-pane-id] nav[data-input-rail] [data-input-cap="up"]');
        await expect(caps).toHaveCount(2);
        for (let pane = 0; pane < 2; pane++) {
          await expect(caps.nth(pane)).toHaveText(shown);
          await expect(caps.nth(pane)).toHaveAttribute("aria-label", `${exact} earlier inputs`);
        }
        await settle(page);
        for (let pane = 0; pane < 2; pane++) {
          const g = await capGeometry(page, pane, true);
          expectWhole(g, `${theme} split pane ${pane} ${shown}`, "flush");
          await shot(page, g, `count-${n}-${theme}-split-${pane}`);
        }

        // The window narrower than 768px hides the list beside an open session.
        await page.setViewportSize({ width: 640, height: 1200 });
        await page.goto(url(PERSON, `&earlier=${n}`));
        const up = page.locator('[data-input-cap="up"]');
        await expect(up).toHaveText(shown);
        await expect(up).toHaveAttribute("aria-label", `${exact} earlier inputs`);
        await settle(page);
        const g = await capGeometry(page, 0, true);
        expectWhole(g, `${theme} 640px ${shown}`, "flush");
        await shot(page, g, `count-${n}-${theme}-640`);
      }
    });
  }
});
