// Queued message list height cap, sticky header, scroll cues, overscroll
// containment, and interactive row actions across 2-item, 28-item, and short
// viewport scenarios (`?fixture=queued-list`).
import { inspectVisualInvariants } from "../lib/invariants.mjs";

export function createQueuedListCheck({ base, out, results, failures, snap }) {
  return async function auditQueuedList(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "queued-list", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `queued-list.${id}`, actual, expected });

    const measure = () =>
      page.evaluate(() => {
        const queue = document.querySelector("[data-server-queue]");
        const header = queue?.querySelector("[data-server-queue-header]") ?? null;
        const rows = queue ? [...queue.querySelectorAll(":scope > [data-queue-row]")] : [];
        const fade = document.querySelector("[data-server-queue-fade]");
        const transcript = document.querySelector(".transcript-scroll");
        const qRect = queue?.getBoundingClientRect() ?? null;
        const hRect = header?.getBoundingClientRect() ?? null;
        const tRect = transcript?.getBoundingClientRect() ?? null;
        const qStyle = queue ? getComputedStyle(queue) : null;
        const hStyle = header ? getComputedStyle(header) : null;
        const rowRect = (el) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { top: +r.top.toFixed(1), bottom: +r.bottom.toFixed(1), height: +r.height.toFixed(1) };
        };
        const naturalChildrenHeight =
          (hRect?.height ?? 0) + rows.reduce((sum, r) => sum + r.getBoundingClientRect().height, 0);
        return {
          win: { w: window.innerWidth, h: window.innerHeight },
          hasQueue: !!queue,
          directRowCount: rows.length,
          queue: queue
            ? {
                clientHeight: queue.clientHeight,
                scrollHeight: queue.scrollHeight,
                scrollTop: queue.scrollTop,
                scrollWidth: queue.scrollWidth,
                clientWidth: queue.clientWidth,
                top: +qRect.top.toFixed(1),
                bottom: +qRect.bottom.toFixed(1),
                overflowY: qStyle.overflowY,
                overscrollY: qStyle.overscrollBehaviorY,
              }
            : null,
          header: header
            ? {
                top: +hRect.top.toFixed(1),
                bottom: +hRect.bottom.toFixed(1),
                height: +hRect.height.toFixed(1),
                position: hStyle.position,
                borderBottomColor: hStyle.borderBottomColor,
              }
            : null,
          firstRow: rowRect(rows[0] ?? null),
          lastRow: rowRect(rows.at(-1) ?? null),
          naturalChildrenHeight: +naturalChildrenHeight.toFixed(1),
          hasFade: !!fade,
          transcript: transcript
            ? {
                clientHeight: transcript.clientHeight,
                scrollHeight: transcript.scrollHeight,
                scrollTop: transcript.scrollTop,
                height: +tRect.height.toFixed(1),
              }
            : null,
          docOverflow: { sw: document.documentElement.scrollWidth, cw: document.documentElement.clientWidth },
          dropped: window.__queuedListDropped ?? [],
        };
      });

    const checkVisuals = async (tag, m) => {
      if (m.docOverflow.sw > m.docOverflow.cw) {
        fail(`${tag}.doc-overflow`, m.docOverflow, "strict scrollWidth <= clientWidth");
      }
      if (m.queue && m.queue.scrollWidth > m.queue.clientWidth) {
        fail(`${tag}.queue-overflow`, { sw: m.queue.scrollWidth, cw: m.queue.clientWidth }, "strict queue scrollWidth <= clientWidth");
      }
      const visuals = await inspectVisualInvariants(page, { only: "[data-server-queue], [data-server-queue] *" });
      if (visuals.invalidRadiusShadow.length) fail(`${tag}.radius-shadow`, visuals.invalidRadiusShadow.slice(0, 5), "V1/V2");
      if (visuals.invalidBorderW.length) fail(`${tag}.border-width`, visuals.invalidBorderW.slice(0, 5), "V3");
      if (visuals.invalidColor.length) fail(`${tag}.color`, visuals.invalidColor.slice(0, 5), "V4/V5");
    };

    try {
      // 1. Compact 2-item queue: natural content height, no vertical scroll or wasted blank space.
      await page.setViewportSize({ width: view.width, height: view.height });
      await page.goto(`${base}ui-audit/index.html?fixture=queued-list&count=2&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-server-queue] [data-queue-row]", { timeout: 5_000 });
      await page.waitForTimeout(100);

      const compact = await measure();
      await checkVisuals("compact", compact);
      if (compact.directRowCount !== 2) {
        fail("compact.direct-rows", compact.directRowCount, "2 direct :scope > [data-queue-row] children");
      }
      if (!compact.queue || compact.queue.scrollHeight > compact.queue.clientHeight + 1) {
        fail("compact.no-scroll", compact.queue, "2 items fit without overflowing");
      }
      if (compact.queue && Math.abs(compact.queue.clientHeight - compact.naturalChildrenHeight) > 2) {
        fail(
          "compact.natural-height",
          { clientHeight: compact.queue.clientHeight, natural: compact.naturalChildrenHeight },
          "container height equals content height with no extra blank space",
        );
      }
      if (compact.hasFade) {
        fail("compact.no-fade", compact.hasFade, "no bottom fade cue when 2 items fit");
      }
      await snap(page, { path: `${out}/queued-list-2-${theme}-${view.name}.png`, animations: "disabled" });

      // 2. Overflowing 28-item queue: capped height, internal scroll, sticky header, fade cue, and clickable actions.
      await page.goto(`${base}ui-audit/index.html?fixture=queued-list&count=28&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-server-queue] [data-queue-row]", { timeout: 5_000 });
      await page.waitForTimeout(100);

      const fullTop = await measure();
      await checkVisuals("many-top", fullTop);
      const maxCap = Math.ceil(Math.min(192, view.height * 0.25)) + 1;
      const minTranscript = view.name === "mobile" ? 300 : 380;

      if (fullTop.directRowCount !== 28) {
        fail("many.direct-rows", fullTop.directRowCount, "28 direct :scope > [data-queue-row] children");
      }
      if (!fullTop.queue || !["auto", "scroll"].includes(fullTop.queue.overflowY)) {
        fail("many.overflow-y", fullTop.queue?.overflowY, "auto or scroll");
      }
      if (fullTop.queue?.overscrollY !== "contain") {
        fail("many.overscroll", fullTop.queue?.overscrollY, "contain");
      }
      if (fullTop.queue && fullTop.queue.clientHeight > maxCap) {
        fail("many.cap", fullTop.queue.clientHeight, `<= ${maxCap}px (min(12rem, 25dvh))`);
      }
      if (fullTop.queue && fullTop.queue.scrollHeight <= fullTop.queue.clientHeight) {
        fail("many.scrollable", fullTop.queue, "scrollHeight > clientHeight");
      }
      if (!fullTop.transcript || fullTop.transcript.clientHeight < minTranscript) {
        fail("many.transcript-height", fullTop.transcript?.clientHeight, `>= ${minTranscript}px`);
      }
      if (!fullTop.hasFade) {
        fail("many.fade-at-top", fullTop.hasFade, "bottom fade cue visible when more rows lie below");
      }
      await snap(page, { path: `${out}/queued-list-28-${theme}-${view.name}.png`, animations: "disabled" });

      // Scroll to middle: sticky header stays pinned at top of queue box, fade remains visible.
      await page.evaluate(() => {
        const q = document.querySelector("[data-server-queue]");
        if (q) q.scrollTop = Math.round((q.scrollHeight - q.clientHeight) / 2);
      });
      await page.waitForTimeout(80);
      const mid = await measure();
      if (!mid.header || !mid.queue || Math.abs(mid.header.top - mid.queue.top) > 1) {
        fail("many.sticky-header-mid", { header: mid.header, queue: mid.queue }, "sticky header stays pinned at top while scrolled");
      }
      if (!mid.hasFade) {
        fail("many.fade-mid", mid.hasFade, "bottom fade cue remains visible in the middle of the list");
      }
      if (view.name === "desktop") {
        await snap(page, { path: `${out}/queued-list-28-mid-${theme}-${view.name}.png`, animations: "disabled" });
      }

      // Scroll to bottom: fade disappears, sticky header stays pinned, last row's remove button is reachable & clickable.
      await page.evaluate(() => {
        const q = document.querySelector("[data-server-queue]");
        if (q) q.scrollTop = q.scrollHeight;
      });
      await page.waitForTimeout(80);
      const atBottom = await measure();
      if (atBottom.hasFade) {
        fail("many.fade-cleared-bottom", atBottom.hasFade, "bottom fade clears at scroll bottom");
      }
      if (!atBottom.header || !atBottom.queue || Math.abs(atBottom.header.top - atBottom.queue.top) > 1) {
        fail("many.sticky-header-bottom", { header: atBottom.header, queue: atBottom.queue }, "sticky header stays pinned at bottom");
      }
      if (!atBottom.lastRow || !atBottom.queue || atBottom.lastRow.bottom > atBottom.queue.bottom + 1.5) {
        fail("many.last-row-visible", { lastRow: atBottom.lastRow, queue: atBottom.queue }, "last row visible inside scroll container");
      }

      const lastDrop = page.locator('[data-server-queue] > [data-queue-row]').last().locator('button[title="remove from queue"]');
      await lastDrop.click();
      await page.waitForFunction(() => (window.__queuedListDropped ?? []).includes("q-28"), undefined, { timeout: 5_000 });

      // Wheel scroll containment check (desktop): wheeling past bottom inside queue does not scroll the transcript.
      let wheelCheck = null;
      if (view.name === "desktop") {
        await page.evaluate(() => {
          const t = document.querySelector(".transcript-scroll");
          if (t) t.scrollTop = 0;
        });
        const qBox = await page.locator("[data-server-queue]").boundingBox();
        if (qBox) {
          await page.mouse.move(qBox.x + qBox.width / 2, qBox.y + qBox.height / 2);
          for (let k = 0; k < 5; k++) {
            await page.mouse.wheel(0, 240);
            await page.waitForTimeout(25);
          }
        }
        wheelCheck = await page.evaluate(() => ({
          transcriptScrollTop: document.querySelector(".transcript-scroll")?.scrollTop ?? -1,
        }));
        if (wheelCheck.transcriptScrollTop !== 0) {
          fail("many.wheel-containment", wheelCheck, "transcript scrollTop stays 0 when wheeling past queue bottom");
        }
      }

      // Scroll back to top: first row sits cleanly below sticky header and its remove button is clickable.
      await page.evaluate(() => {
        const q = document.querySelector("[data-server-queue]");
        if (q) q.scrollTop = 0;
      });
      await page.waitForTimeout(80);
      const backTop = await measure();
      if (!backTop.firstRow || !backTop.header || backTop.firstRow.top < backTop.header.bottom - 0.5) {
        fail("many.first-row-clear-of-header", { firstRow: backTop.firstRow, header: backTop.header }, "first row sits below sticky header");
      }
      const firstDrop = page.locator('[data-server-queue] > [data-queue-row]').first().locator('button[title="remove from queue"]');
      await firstDrop.click();
      await page.waitForFunction(() => (window.__queuedListDropped ?? []).includes("q-1"), undefined, { timeout: 5_000 });

      // 3. Short desktop viewport (1280x600) with 28 items: capped to 25dvh (150px) and transcript stays >= 160px.
      let shortVp = null;
      if (view.name === "desktop") {
        await page.setViewportSize({ width: 1280, height: 600 });
        await page.goto(`${base}ui-audit/index.html?fixture=queued-list&count=28&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForSelector("[data-server-queue] [data-queue-row]", { timeout: 5_000 });
        await page.waitForTimeout(100);
        shortVp = await measure();
        await checkVisuals("short-1280x600", shortVp);
        if (!shortVp.queue || shortVp.queue.clientHeight > 151) {
          fail("short.cap", shortVp.queue?.clientHeight, "<= 151px (25dvh at 600px height)");
        }
        if (!shortVp.transcript || shortVp.transcript.clientHeight < 160) {
          fail("short.transcript-height", shortVp.transcript?.clientHeight, ">= 160px on 1280x600");
        }
        await snap(page, { path: `${out}/queued-list-28-short-${theme}.png`, animations: "disabled" });
        await page.setViewportSize({ width: view.width, height: view.height });
      }

      results.push({ ...scope, compact, fullTop, mid, atBottom, wheelCheck, backTop, shortVp });
    } finally {
      await page.close();
    }
  };
}
