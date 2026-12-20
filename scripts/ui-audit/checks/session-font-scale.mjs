import { inspectVisualInvariants } from "../lib/invariants.mjs";

const SCALES = [
  { name: "small", pct: "87.5%", factor: 0.875 },
  { name: "xlarge", pct: "125%", factor: 1.25 },
];

const TOLERANCE_PX = 0.5;

const TARGETS = [
  { key: "body", selector: "body", expected: { desktop: [13, 19.5], mobile: [13, 19.5] } },
  { key: "paragraph", selector: '[data-audit-case="assistant-reply"] p', expected: { desktop: [13, 21], mobile: [14, 22] } },
  { key: "heading", selector: '[data-audit-case="assistant-reply"] h2', expected: { desktop: [13, 21], mobile: [13, 22] } },
  { key: "inlineCode", selector: '[data-audit-case="assistant-reply"] p code', expected: { desktop: [11.7, 21], mobile: [12.6, 22] } },
  { key: "codeBlock", selector: '[data-audit-case="assistant-reply"] pre code', expected: { desktop: [11, 18], mobile: [11, 18] } },
  { key: "userMessage", selector: '[data-audit-case="user-message"] p', expected: { desktop: [13, 21], mobile: [14, 22] } },
  { key: "collapsiblePre", selector: '[data-audit-case="tool-call"] [data-step-row="tool"] pre', expected: { desktop: [11, 18], mobile: [11, 18] } },
  { key: "diffRows", selector: '[data-audit-case="tool-diff"] div[data-diff]', expected: { desktop: [11, 18], mobile: [11, 18] } },
  { key: "detailPre", selector: '[data-audit-case="tool-detail-pre"] pre', expected: { desktop: [11, 18], mobile: [11, 18] } },
  { key: "bubbleModel", selector: '[data-audit-case="bubble-model"] [title="Model B"]', expected: { desktop: [10, 15], mobile: [10, 15] } },
  { key: "syntheticHeader", selector: '[data-audit-case="synthetic-notice"] [data-signal="warn"] > div:first-of-type', expected: { desktop: [10, 15], mobile: [10, 15] } },
  { key: "questionHeader", selector: '[data-audit-case="question-card"] [data-question] > div:first-of-type', expected: { desktop: [10, 14], mobile: [10, 14] } },
  { key: "questionSettled", selector: '[data-audit-case="question-card"] [data-settled="answered"]', expected: { desktop: [10, 15], mobile: [10, 15] } },
  { key: "mermaidSource", selector: '[data-audit-case="mermaid-source"] [data-mermaid-diagram] pre code', expected: { desktop: [11, 18], mobile: [11, 18] } },
  { key: "mathCopied", selector: '[data-audit-case="math-copied"] .math[data-copied]', pseudo: "::after", expected: { desktop: [10, 16], mobile: [10, 16] } },
];

async function measureScale(page, pct) {
  return page.evaluate(
    async ({ rootPct, targets }) => {
      document.documentElement.style.fontSize = rootPct;
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

      const container = document.querySelector("[data-transcript-items]");
      const directChildren = container ? container.querySelectorAll(":scope > [data-audit-case]").length : 0;

      const styles = {};
      for (const { key, selector, pseudo } of targets) {
        const nodes = document.querySelectorAll(selector);
        const first = nodes[0];
        if (!first) {
          styles[key] = { count: 0, fontSize: null, lineHeight: null };
          continue;
        }
        const computed = pseudo ? getComputedStyle(first, pseudo) : getComputedStyle(first);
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
 * `font-size` and `line-height` across every migrated transcript element scale
 * proportionally from the 100% baseline within ±0.5px, preserving inherited
 * line-heights on font-size-only tokens and zero horizontal overflow at 390px.
 */
export function createSessionFontScaleCheck({ base, out, results, failures, snap }) {
  return async function auditSessionFontScale(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "session-font-scale", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `session-font-scale.${id}`, actual, expected });
    try {
      await page.goto(`${base}ui-audit/index.html?fixture=session-font-scale&theme=${theme}`);
      await page.waitForSelector('[data-audit-case="assistant-reply"] pre code');
      // Wait for Mermaid diagram to render, then switch to its source view (`mermaid-block.tsx`).
      const mermaidToggle = page.locator('[data-audit-case="mermaid-source"] [data-mermaid-diagram] button');
      await mermaidToggle.waitFor({ state: "visible", timeout: 10_000 });
      await mermaidToggle.click();
      await page.waitForSelector('[data-audit-case="mermaid-source"] [data-mermaid-diagram] pre code');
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

      const vpKey = view.name === "mobile" ? "mobile" : "desktop";
      for (const { key, expected } of TARGETS) {
        const b = baseline.styles[key];
        if (!b || b.count <= 0 || !Number.isFinite(b.fontSize) || !Number.isFinite(b.lineHeight)) {
          fail(`baseline.${key}`, b, "matched > 0 with numeric computed font-size and line-height");
          continue;
        }
        const [wantFs, wantLh] = expected[vpKey];
        if (Math.abs(b.fontSize - wantFs) > TOLERANCE_PX) {
          fail(`baseline.${key}.font-size`, b.fontSize, `${wantFs}px (±${TOLERANCE_PX}px)`);
        }
        if (Math.abs(b.lineHeight - wantLh) > TOLERANCE_PX) {
          fail(`baseline.${key}.line-height`, b.lineHeight, `${wantLh}px (±${TOLERANCE_PX}px)`);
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
          if (!b || !m || m.count <= 0 || !Number.isFinite(b.fontSize) || !Number.isFinite(m.fontSize)) continue;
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
