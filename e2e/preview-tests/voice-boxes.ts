import type { Page } from "@playwright/test";

export interface Box {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * Measure every selector in one `page.evaluate` once all of them and their
 * ancestors have finished any finite CSS transition or animation and report
 * identical rects across two consecutive animation frames.
 */
export async function steadyBoxes<const T extends readonly string[]>(
  page: Page,
  selectors: T,
  timeoutMs = 5_000,
): Promise<{ [K in keyof T]: Box }> {
  return page.evaluate(
    ({ sels, limit }) =>
      new Promise<Box[]>((resolve, reject) => {
        const deadline = performance.now() + limit;
        const snap = (): Box[] | null => {
          const rects: Box[] = [];
          for (const sel of sels) {
            const el = document.querySelector(sel);
            if (!el) return null;
            const { x, y, width, height } = el.getBoundingClientRect();
            if (width === 0 && height === 0) return null;
            rects.push({ x, y, width, height });
          }
          return rects;
        };
        const moving = (): boolean => {
          for (const sel of sels) {
            for (let el = document.querySelector(sel); el; el = el.parentElement) {
              if (el.hasAttribute("data-starting-style") || el.hasAttribute("data-ending-style")) return true;
              const anims = typeof el.getAnimations === "function" ? el.getAnimations() : [];
              if (anims.some((a) => a.playState === "running" && a.effect?.getComputedTiming().iterations !== Infinity)) {
                return true;
              }
            }
          }
          return false;
        };
        const same = (a: Box[], b: Box[]) =>
          a.length === b.length &&
          a.every((r, i) => {
            const o = b[i]!;
            return r.x === o.x && r.y === o.y && r.width === o.width && r.height === o.height;
          });

        let prev: Box[] | null = null;
        const tick = () => {
          const cur = snap();
          if (cur && !moving() && prev && same(prev, cur)) {
            resolve(cur);
            return;
          }
          if (performance.now() > deadline) {
            reject(new Error(`boxes did not settle within ${limit}ms: ${sels.join(", ")}`));
            return;
          }
          prev = cur && !moving() ? cur : null;
          requestAnimationFrame(tick);
        };
        requestAnimationFrame(tick);
      }),
    { sels: [...selectors], limit: timeoutMs },
  ) as Promise<{ [K in keyof T]: Box }>;
}
