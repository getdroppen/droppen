import { elevationTokens, inspectVisualInvariants, RULES } from "../lib/invariants.mjs";

const HINT = "[data-rail-hint]";
const ENTRY = "nav[data-fixture-root] button";

/**
 * The rail's hover hint (fixture `rail-hint`, `components/ui/rail-hint.tsx`):
 * nothing until the pointer rests on an entry, then a floating layer like the
 * menus (docs/ui-spec.md §2): the pop surface, its line, the 6px corner and
 * the popover shadow.
 */
export function createRailHintCheck({ base, out, results, failures, snap }) {
  return async function auditRailHint(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "rail-hint", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `rail-hint.${id}`, actual, expected });
    try {
      await page.goto(`${base}ui-audit/index.html?fixture=rail-hint&theme=${theme}`);
      await page.waitForSelector(ENTRY);
      await page.evaluate(() => document.fonts.ready);
      const resting = await page.locator(HINT).count();
      await page.locator(ENTRY).first().hover();
      const shown = await page
        .waitForFunction((sel) => {
          const e = document.querySelector(sel);
          return e && getComputedStyle(e).opacity === "1" && !e.hasAttribute("data-starting-style");
        }, HINT, { timeout: 3_000 })
        .then(() => true, () => false);
      const hint = shown
        ? await page.evaluate((sel) => {
            const e = document.querySelector(sel);
            const s = getComputedStyle(e);
            const probe = document.body.appendChild(document.createElement("span"));
            const color = (name) => {
              probe.style.color = `var(--color-${name})`;
              return getComputedStyle(probe).color;
            };
            const tokens = { pop: color("pop"), line: color("border-pop") };
            probe.remove();
            return { text: (e.textContent ?? "").trim(), radius: s.borderRadius, shadow: s.boxShadow, bg: s.backgroundColor, line: s.borderTopColor, lineW: s.borderTopWidth, tokens };
          }, HINT)
        : null;
      const tokens = await elevationTokens(page);
      const { invalidRadiusShadow } = await inspectVisualInvariants(page, { extraSelectors: [HINT] });
      results.push({ ...scope, resting, hint, invalidRadiusShadow });
      await snap(page, { path: `${out}/rail-hint-${theme}-${view.name}.png` });

      if (resting !== 0) fail("hover-only", resting, "no hint before the pointer rests on an entry");
      if (!hint) return fail("shown", null, "the hint shows on hover");
      if (hint.text !== "Sessions") fail("label", hint.text, "the entry's label");
      if (hint.radius !== "6px") fail("radius", hint.radius, "6px, the floating layers' corner (rounded-md)");
      if (RULES.elevation(hint.shadow) !== tokens[1]) fail("shadow", hint.shadow, "the popover shadow (shadow-popover)");
      if (hint.bg !== hint.tokens.pop || hint.line !== hint.tokens.line || hint.lineW !== "1px") {
        fail("surface", { bg: hint.bg, line: hint.line, lineW: hint.lineW }, `the pop surface ${hint.tokens.pop} with a 1px ${hint.tokens.line} line`);
      }
      if (invalidRadiusShadow.length) fail("radius-shadow", invalidRadiusShadow.slice(0, 5), "V1/V2 on the rail and its hint");
    } finally {
      await page.close();
    }
  };
}
