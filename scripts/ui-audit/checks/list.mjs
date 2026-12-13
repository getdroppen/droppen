import { inspectVisualInvariants } from "../lib/invariants.mjs";

const menu = '[data-slot="dropdown-menu-content"]';

// Runs in the page. Compare rendered cells rather than parsing a grid template.
function measureList() {
  const root = document.querySelector("[data-fixture-root]");
  const all = (selector, scope = document) => [...scope.querySelectorAll(selector)];
  const rect = (el) => el.getBoundingClientRect();
  const visible = (el) => rect(el).width && rect(el).height;
  const heights = (selector) => all(selector).filter(visible).map((el) => rect(el).height);
  const rows = all("ul > li", root);
  const normal = root.querySelector('[data-density="normal"]');
  const compact = root.querySelector('[data-density="compact"]');
  const columns = {};
  for (const slot of ["leading", "main", "status", "toggle", "actions"]) {
    // The narrow action group is right aligned. Test and Retry differ in width.
    const edge = slot === "actions" && rect(normal).width < 44 * 16 ? "right" : "left";
    columns[slot] = all(`[data-list-${slot}]`, normal).map((el) => rect(el)[edge]);
  }
  const lines = rows.map((el) => {
    const style = getComputedStyle(el);
    return [parseFloat(style.borderTopWidth), parseFloat(style.borderBottomWidth)];
  });
  const title = getComputedStyle(normal.querySelector("[data-list-main] [id]"));
  const fg = getComputedStyle(document.body).color;
  const bg = getComputedStyle(document.body).backgroundColor;
  const primary = all('[data-variant="primary"]').filter(visible).map((el) => {
    const style = getComputedStyle(el);
    return style.backgroundColor === fg && style.color === bg;
  });
  const overflow = all(
    "main, ul, li, [data-list-summary], [data-list-details], [data-list-state], [role=menu]",
  ).filter(visible).filter((el) => el.scrollWidth > el.clientWidth + 1 ||
    rect(el).left < -1 || rect(el).right > innerWidth + 1).map((el) => el.outerHTML.slice(0, 90));
  return {
    normal: heights('[data-density="normal"] [data-list-summary]'),
    compact: heights('[data-density="compact"] [data-list-summary]'),
    title: [title.fontSize, title.lineHeight, title.fontWeight],
    columns, lines, overflow, primary,
    details: all("[data-list-details]").filter(visible).map((el) => getComputedStyle(el).borderTopWidth),
    compactInset: rect(compact.querySelector("[data-list-main]")).left - rect(compact).left,
    buttons: heights('[data-list-actions] button:not([aria-haspopup]), [data-list-state] button'),
    switches: heights('[role="switch"]'),
    items: heights('[role="menuitem"]'),
    coarse: matchMedia("(pointer: coarse)").matches,
    stacked: rect(normal.querySelector("[data-list-status]")).top >= rect(normal.querySelector("[data-list-main]")).bottom,
  };
}

export function createListCheck({ base, out, results, failures, snap }) {
  return async function auditList(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "list", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `list.${id}`, actual, expected });
    const capture = async (state) => {
      const visuals = await inspectVisualInvariants(page, { extraSelectors: [menu] });
      const m = await page.evaluate(measureList);
      results.push({ ...scope, state, visuals, ...m });
      for (const [rule, errors] of Object.entries(visuals)) {
        if (errors.length) fail(`${state}.${rule}`, errors.slice(0, 3), "V1–5: no visual violations");
      }
      const sizes = (name, target, count, minimum = false) => {
        const values = m[name];
        if (values.length !== count || values.some((v) => minimum ? v < target : v !== target)) {
          fail(`${state}.${name}`, values, `${count} heights ${minimum ? ">=" : "="} ${target}px`);
        }
      };
      sizes("buttons", 28, 4);
      sizes("switches", m.coarse ? 36 : 28, 4);
      if (state === "menu") sizes("items", m.coarse ? 44 : 32, 2, true);
      if (m.primary.length > 1 || m.primary.includes(false)) fail("primary", m.primary, "V10: at most one ink primary");
      sizes("normal", 56, 3, true);
      sizes("compact", 44, 2, true);
      if (m.title.join("/") !== "13px/18px/400") fail("title", m.title, "13px/18px/400");
      if (m.lines.some(([top, bottom], i) => top !== (i === 0 || i === 3 ? 0 : 1) || bottom !== 0)) {
        fail("separators", m.lines, "V14: one 1px line between adjacent rows");
      }
      if (state !== "rows" && (m.details.length !== 2 || m.details.some((width) => width !== "1px"))) {
        fail("details", m.details, "V14: both expanded regions have a 1px divider");
      }
      if (m.compactInset !== 12) fail("empty-columns", m.compactInset, "V14: only 12px padding before compact titles");
      if (m.stacked !== (view.name === "mobile")) fail("stacking", m.stacked, "V14: status below title on mobile only");
      for (const [slot, xs] of Object.entries(m.columns)) {
        if (xs.length !== 3 || Math.max(...xs) - Math.min(...xs) > 1) fail(slot, xs, "V14: aligned column edges within 1px");
      }
      if (m.overflow.length) fail(`${state}.overflow`, m.overflow, "V14: no horizontal overflow");
      await snap(page, { path: `${out}/list-${state}-${theme}-${view.name}.png` });
    };
    const checkFocus = async (selector) => {
      const focus = await page.evaluate((sel) => {
        const el = document.activeElement;
        const style = getComputedStyle(el);
        return {
          match: el === document.querySelector(sel) && el.matches(":focus-visible"),
          outline: style.outlineWidth === "2px" && style.outlineStyle === "solid" &&
            style.outlineOffset === "1px" && style.outlineColor === getComputedStyle(document.body).color,
        };
      }, selector);
      if (!focus.match || !focus.outline) fail("focus", { selector, ...focus }, "V14: keyboard focus with 2px ink outline offset 1px");
    };
    try {
      await page.goto(`${base}ui-audit/index.html?fixture=list&theme=${theme}`);
      await page.waitForSelector("[data-list-summary]");
      await page.evaluate(() => document.fonts.ready);
      await capture("rows");
      const press = (key) => page.keyboard.press(key);
      await press("Tab");
      await checkFocus("[data-list-summary] button[aria-controls]");
      await press("Enter");
      await page.locator("[data-list-summary] button[aria-controls]").last().click();
      await capture("expanded");
      // Return to the first disclosure and traverse its independent controls.
      await page.locator("[data-list-summary] button[aria-controls]").first().focus();
      const trigger = '[data-slot="dropdown-menu-trigger"]';
      for (const selector of ['[role="switch"]', "[data-list-actions] button", trigger]) {
        await press("Tab");
        await checkFocus(selector);
      }
      await press("ArrowDown");
      await page.waitForFunction((selector) => {
        const popup = document.querySelector(selector);
        return popup && getComputedStyle(popup).opacity === "1" && !popup.hasAttribute("data-starting-style");
      }, menu);
      await capture("menu");
      await press("Escape");
      await page.waitForSelector(menu, { state: "hidden" });
      await checkFocus(trigger);
    } finally {
      await page.close();
    }
  };
}
