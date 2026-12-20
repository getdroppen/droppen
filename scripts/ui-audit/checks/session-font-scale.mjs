import { inspectVisualInvariants } from "../lib/invariants.mjs";

const SCALES = [
  { name: "small", pct: "87.5%", factor: 0.875 },
  { name: "xlarge", pct: "125%", factor: 1.25 },
];

const TOLERANCE_PX = 0.5;

const TARGETS = [
  { key: "body", selector: "body" },
  { key: "paragraph", selector: '[data-audit-case="assistant-reply"] p' },
  { key: "heading", selector: '[data-audit-case="assistant-reply"] h2' },
  { key: "inlineCode", selector: '[data-audit-case="assistant-reply"] p code' },
  { key: "codeBlock", selector: '[data-audit-case="assistant-reply"] pre code' },
  { key: "userMessage", selector: '[data-audit-case="user-message"] p' },
  { key: "toolRow", selector: '[data-audit-case="tool-call"] [data-step-row="tool"] summary > span' },
];

async function measureScale(page, pct) {
  return page.evaluate(
    async ({ rootPct, targets }) => {
      document.documentElement.style.fontSize = rootPct;
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

      const container = document.querySelector("[data-transcript-items]");
      const directChildren = container ? container.querySelectorAll(":scope > [data-audit-case]").length : 0;

      const styles = {};
      for (const { key, selector } of targets) {
        const nodes = document.querySelectorAll(selector);
        const first = nodes[0];
        if (!first) {
          styles[key] = { count: 0, fontSize: null, lineHeight: null };
          continue;
        }
        const computed = getComputedStyle(first);
        styles[key] = {
          count: nodes.length,
          fontSize: Number.parseFloat(computed.fontSize),
          lineHeight: Number.parseFloat(computed.lineHeight),
        };
      }

      const scroller = document.querySelector("[data-transcript-scroller]");
      const docEl = document.documentElement;
      const overflow = {
        docScrollWidth: docEl.scrollWidth,
        docClientWidth: docEl.clientWidth,
        scrollerScrollWidth: scroller ? scroller.scrollWidth : null,
        scrollerClientWidth: scroller ? scroller.clientWidth : null,
      };
      return { rootPct, directChildren, styles, overflow };
    },
    { rootPct: pct, targets: TARGETS },
  );
}

/**
 * Session transcript font-size scaling check (`?fixture=session-font-scale`):
 * switches `<html>` font-size to 87.5% and 125% and verifies that computed
 * `font-size` and `line-height` across transcript elements scale proportionally
 * from the 100% baseline within ±0.5px, with zero horizontal overflow at 390px.
 */
export function createSessionFontScaleCheck({ base, out, results, failures, snap }) {
  return async function auditSessionFontScale(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "session-font-scale", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `session-font-scale.${id}`, actual, expected });
    try {
      await page.goto(`${base}ui-audit/index.html?fixture=session-font-scale&theme=${theme}`);
      await page.waitForSelector('[data-audit-case="assistant-reply"] pre code');
      await page.evaluate(() => document.fonts.ready);

      const baseline = await measureScale(page, "100%");
      const scaled = {};
      for (const scale of SCALES) {
        scaled[scale.name] = await measureScale(page, scale.pct);
      }

      // Restore default scale before visual invariant check and audit snapshot.
      await page.evaluate(async () => {
        document.documentElement.style.fontSize = "100%";
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      });

      const { invalidRadiusShadow } = await inspectVisualInvariants(page);
      results.push({ ...scope, baseline, scaled, invalidRadiusShadow });
      await snap(page, { path: `${out}/session-font-scale-${theme}-${view.name}.png` });

      if (baseline.directChildren <= 0) {
        fail("direct-children", baseline.directChildren, "> 0 direct [data-audit-case] children");
      }

      for (const { key } of TARGETS) {
        const b = baseline.styles[key];
        if (!b || b.count <= 0 || !Number.isFinite(b.fontSize) || !Number.isFinite(b.lineHeight)) {
          fail(`baseline.${key}`, b, "matched > 0 with numeric computed font-size and line-height");
        }
      }

      const checkOverflow = (label, ov) => {
        if (ov.docScrollWidth > ov.docClientWidth) {
          fail(`${label}.doc-overflow`, ov, "documentElement.scrollWidth <= clientWidth");
        }
        if (ov.scrollerScrollWidth === null || ov.scrollerClientWidth === null) {
          fail(`${label}.scroller-missing`, ov, "transcript scroller present");
        } else if (ov.scrollerScrollWidth > ov.scrollerClientWidth) {
          fail(`${label}.scroller-overflow`, ov, "scroller.scrollWidth <= clientWidth");
        }
      };
      checkOverflow("default", baseline.overflow);

      for (const scale of SCALES) {
        const cur = scaled[scale.name];
        checkOverflow(scale.name, cur.overflow);
        for (const { key } of TARGETS) {
          const b = baseline.styles[key];
          const m = cur.styles[key];
          if (!b || !m || !Number.isFinite(b.fontSize) || !Number.isFinite(m.fontSize)) continue;
          const expectedFs = b.fontSize * scale.factor;
          const expectedLh = b.lineHeight * scale.factor;
          if (Math.abs(m.fontSize - expectedFs) > TOLERANCE_PX) {
            fail(
              `${scale.name}.${key}.font-size`,
              { base: b.fontSize, actual: m.fontSize },
              `${expectedFs.toFixed(2)}px (±${TOLERANCE_PX}px)`,
            );
          }
          if (Math.abs(m.lineHeight - expectedLh) > TOLERANCE_PX) {
            fail(
              `${scale.name}.${key}.line-height`,
              { base: b.lineHeight, actual: m.lineHeight },
              `${expectedLh.toFixed(2)}px (±${TOLERANCE_PX}px)`,
            );
          }
        }
      }

      if (invalidRadiusShadow.length) {
        fail("radius-shadow", invalidRadiusShadow.slice(0, 5), "V1/V2 radius and shadow invariants");
      }
    } finally {
      await page.close();
    }
  };
}
