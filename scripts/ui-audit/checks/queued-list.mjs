// Queued message list (ServerQueueList + OutboxList) height cap, pane-relative
// cqh vertical split sizing, sticky header & bottom notice padding, fade cue
// click-through, overscroll containment, and interactive row actions
// (`?fixture=queued-list`).
import { inspectVisualInvariants } from "../lib/invariants.mjs";

export function createQueuedListCheck({ base, out, results, failures, snap }) {
  return async function auditQueuedList(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "queued-list", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `queued-list.${id}`, actual, expected });

    const measure = (containerSelector = "") =>
      page.evaluate((prefix) => {
        const root = prefix ? document.querySelector(prefix) : document;
        const pane = root?.querySelector(".session-pane-container") ?? null;
        const queue = root?.querySelector("[data-server-queue]") ?? null;
        const header = queue?.querySelector("[data-server-queue-header]") ?? null;
        const rows = queue ? [...queue.querySelectorAll(":scope > [data-queue-row]")] : [];
        const fade = root?.querySelector("[data-server-queue-fade]") ?? null;
        const notice = queue?.querySelector("[data-queue-notice-banner]") ?? null;
        const transcript = root?.querySelector(".transcript-scroll") ?? null;
        const qRect = queue?.getBoundingClientRect() ?? null;
        const hRect = header?.getBoundingClientRect() ?? null;
        const tRect = transcript?.getBoundingClientRect() ?? null;
        const pRect = pane?.getBoundingClientRect() ?? null;
        const nRect = notice?.getBoundingClientRect() ?? null;
        const qStyle = queue ? getComputedStyle(queue) : null;
        const hStyle = header ? getComputedStyle(header) : null;
        const nStyle = notice ? getComputedStyle(notice) : null;
        const rowRect = (el) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { top: +r.top.toFixed(1), bottom: +r.bottom.toFixed(1), height: +r.height.toFixed(1) };
        };
        const naturalChildrenHeight =
          (hRect?.height ?? 0) + rows.reduce((sum, r) => sum + r.getBoundingClientRect().height, 0);
        return {
          win: { w: window.innerWidth, h: window.innerHeight },
          pane: pRect ? { w: +pRect.width.toFixed(1), h: +pRect.height.toFixed(1) } : null,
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
                overflowX: qStyle.overflowX,
                overflowY: qStyle.overflowY,
                overscrollY: qStyle.overscrollBehaviorY,
                scrollPaddingTop: parseFloat(qStyle.scrollPaddingTop) || 0,
                scrollPaddingBottom: parseFloat(qStyle.scrollPaddingBottom) || 0,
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
          notice: notice
            ? {
                top: +nRect.top.toFixed(1),
                bottom: +nRect.bottom.toFixed(1),
                height: +nRect.height.toFixed(1),
                position: nStyle.position,
                bottomCss: nStyle.bottom,
              }
            : null,
          firstRow: rowRect(rows[0] ?? null),
          lastRow: rowRect(rows.at(-1) ?? null),
          naturalChildrenHeight: +naturalChildrenHeight.toFixed(1),
          hasFade: !!fade,
          fadePointerEvents: fade ? getComputedStyle(fade).pointerEvents : null,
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
      }, containerSelector);

    const checkVisuals = async (tag, m, only = "[data-server-queue], [data-server-queue] *") => {
      if (m.docOverflow.sw > m.docOverflow.cw) {
        fail(`${tag}.doc-overflow`, m.docOverflow, "strict scrollWidth <= clientWidth");
      }
      if (m.queue && m.queue.scrollWidth > m.queue.clientWidth) {
        fail(`${tag}.queue-overflow`, { sw: m.queue.scrollWidth, cw: m.queue.clientWidth }, "strict queue scrollWidth <= clientWidth");
      }
      const visuals = await inspectVisualInvariants(page, { only });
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

      // 2. Overflowing 28-item queue: capped height, internal scroll, sticky header, fade cue + click-through, bottom notice, and actions.
      await page.goto(`${base}ui-audit/index.html?fixture=queued-list&count=28&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-server-queue] [data-queue-row]", { timeout: 5_000 });
      await page.waitForTimeout(100);

      const fullTop = await measure();
      await checkVisuals("many-top", fullTop);
      const maxCap = Math.ceil(Math.min(192, (fullTop.pane?.h ?? view.height) * 0.2)) + 1;
      const minTranscript = view.name === "mobile" ? 320 : 400;

      if (fullTop.directRowCount !== 28) {
        fail("many.direct-rows", fullTop.directRowCount, "28 direct :scope > [data-queue-row] children");
      }
      if (!fullTop.queue || fullTop.queue.overflowX !== "hidden" || !["auto", "scroll"].includes(fullTop.queue.overflowY)) {
        fail("many.overflow", { x: fullTop.queue?.overflowX, y: fullTop.queue?.overflowY }, "overflowX=hidden, overflowY=auto|scroll");
      }
      if (fullTop.queue?.overscrollY !== "contain") {
        fail("many.overscroll", fullTop.queue?.overscrollY, "contain");
      }
      if (fullTop.queue && fullTop.queue.clientHeight > maxCap) {
        fail("many.cap", fullTop.queue.clientHeight, `<= ${maxCap}px (min(12rem, 20cqh))`);
      }
      if (fullTop.queue && fullTop.queue.scrollHeight <= fullTop.queue.clientHeight) {
        fail("many.scrollable", fullTop.queue, "scrollHeight > clientHeight");
      }
      if (!fullTop.transcript || fullTop.transcript.clientHeight < minTranscript) {
        fail("many.transcript-height", fullTop.transcript?.clientHeight, `>= ${minTranscript}px`);
      }
      if (!fullTop.hasFade || fullTop.fadePointerEvents !== "none") {
        fail("many.fade-at-top", { hasFade: fullTop.hasFade, pointerEvents: fullTop.fadePointerEvents }, "bottom fade visible with pointer-events: none");
      }
      await snap(page, { path: `${out}/queued-list-28-${theme}-${view.name}.png`, animations: "disabled" });

      // While bottom fade is visible at scrollTop=0, click remove (×) on the last fully-visible row near the fade edge.
      const lastVisibleIdx = await page.evaluate(() => {
        const q = document.querySelector("[data-server-queue]");
        if (!q) return -1;
        const qBottom = q.getBoundingClientRect().bottom;
        const rows = [...q.querySelectorAll(":scope > [data-queue-row]")];
        let idx = -1;
        for (let i = 0; i < rows.length; i++) {
          const r = rows[i].getBoundingClientRect();
          if (r.top < qBottom - 4 && r.bottom <= qBottom + 4) idx = i;
        }
        return idx;
      });
      if (lastVisibleIdx < 0) {
        fail("many.fade-click-target", lastVisibleIdx, "visible row index near bottom fade >= 0");
      } else {
        const expectedQid = `q-${lastVisibleIdx + 1}`;
        await page
          .locator("[data-server-queue] > [data-queue-row]")
          .nth(lastVisibleIdx)
          .locator('button[title="remove from queue"]')
          .click();
        await page.waitForFunction(
          (qid) => (window.__queuedListDropped ?? []).includes(qid),
          expectedQid,
          { timeout: 5_000 },
        );
      }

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

      const lastDrop = page.locator("[data-server-queue] > [data-queue-row]").last().locator('button[title="remove from queue"]');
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

      // Scroll back to top: first row sits cleanly below sticky header, trigger steer for sticky bottom notice, then drop row #2.
      await page.evaluate(() => {
        const q = document.querySelector("[data-server-queue]");
        if (q) q.scrollTop = 0;
      });
      await page.waitForTimeout(80);
      const backTop = await measure();
      if (!backTop.firstRow || !backTop.header || backTop.firstRow.top < backTop.header.bottom - 0.5) {
        fail("many.first-row-clear-of-header", { firstRow: backTop.firstRow, header: backTop.header }, "first row sits below sticky header");
      }
      await page
        .locator("[data-server-queue] > [data-queue-row]")
        .first()
        .locator('button[title="deliver now, ahead of the turn in flight"]')
        .click();
      await page.waitForSelector('[data-server-queue] [data-queue-notice-banner="info"]', { timeout: 5_000 });
      await page.waitForTimeout(80);
      const withNotice = await measure();
      if (
        !withNotice.notice ||
        withNotice.notice.position !== "sticky" ||
        withNotice.notice.bottomCss !== "0px" ||
        !withNotice.queue ||
        withNotice.queue.scrollPaddingBottom < withNotice.notice.height - 1 ||
        withNotice.hasFade
      ) {
        fail(
          "many.sticky-bottom-notice",
          { notice: withNotice.notice, scrollPb: withNotice.queue?.scrollPaddingBottom, hasFade: withNotice.hasFade },
          "sticky bottom notice with matching scroll-padding-bottom and bottom fade suppressed",
        );
      }
      const secondDrop = page.locator("[data-server-queue] > [data-queue-row]").nth(1).locator('button[title="remove from queue"]');
      await secondDrop.click();
      await page.waitForFunction(() => (window.__queuedListDropped ?? []).includes("q-2"), undefined, { timeout: 5_000 });

      // 3. Short desktop viewport (1280x600) & 50/50 vertical split (1280x860) with 28 items.
      let shortVp = null;
      let splitCol = null;
      if (view.name === "desktop") {
        await page.setViewportSize({ width: 1280, height: 600 });
        await page.goto(`${base}ui-audit/index.html?fixture=queued-list&count=28&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForSelector("[data-server-queue] [data-queue-row]", { timeout: 5_000 });
        await page.waitForTimeout(100);
        shortVp = await measure();
        await checkVisuals("short-1280x600", shortVp);
        if (!shortVp.queue || shortVp.queue.clientHeight > 121) {
          fail("short.cap", shortVp.queue?.clientHeight, "<= 121px (20cqh at 600px height)");
        }
        if (!shortVp.transcript || shortVp.transcript.clientHeight < 180) {
          fail("short.transcript-height", shortVp.transcript?.clientHeight, ">= 180px on 1280x600");
        }
        await snap(page, { path: `${out}/queued-list-28-short-${theme}.png`, animations: "disabled" });

        // 50/50 vertical split on 1280x860: pane height ~413.5px, queue caps via 20cqh (~83px), transcript keeps >= 60px (vs 0px with dvh).
        await page.setViewportSize({ width: 1280, height: 860 });
        await page.goto(`${base}ui-audit/index.html?fixture=queued-list&mode=split&count=28&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForSelector('[data-pane-id="pane-top"] [data-server-queue] [data-queue-row]', { timeout: 5_000 });
        await page.waitForTimeout(100);
        splitCol = await measure('[data-pane-id="pane-top"]');
        await checkVisuals("split-col-50-50", splitCol, '[data-pane-id="pane-top"] [data-server-queue], [data-pane-id="pane-top"] [data-server-queue] *');
        const splitCap = Math.ceil((splitCol.pane?.h ?? 414) * 0.2) + 1;
        if (!splitCol.pane || splitCol.pane.h < 400 || splitCol.pane.h > 440) {
          fail("split.pane-height", splitCol.pane, "50/50 vertical split pane height ~413.5px");
        }
        if (!splitCol.queue || splitCol.queue.clientHeight > splitCap || splitCol.queue.scrollHeight <= splitCol.queue.clientHeight) {
          fail("split.queue-cap", { queue: splitCol.queue, splitCap }, `<= ${splitCap}px (20cqh) and scrollable`);
        }
        if (!splitCol.transcript || splitCol.transcript.clientHeight < 60) {
          fail("split.transcript-height", splitCol.transcript?.clientHeight, ">= 60px in 50/50 vertical split");
        }
        await snap(page, { path: `${out}/queued-list-split-${theme}.png`, animations: "disabled" });
        await page.setViewportSize({ width: view.width, height: view.height });
      }

      // 4. OutboxList: compact 2-item natural height + overflowing 16-item paused list with single-line sticky header & non-sticky warning.
      await page.goto(`${base}ui-audit/index.html?fixture=queued-list&mode=outbox&count=2&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-outbox-list] [data-outbox-row]", { timeout: 5_000 });
      await page.waitForTimeout(80);
      const outboxCompact = await page.evaluate(() => {
        const list = document.querySelector("[data-outbox-list]");
        const header = list?.querySelector("[data-outbox-header]");
        const rows = list ? [...list.querySelectorAll(":scope > [data-outbox-row]")] : [];
        const natural = (header?.getBoundingClientRect().height ?? 0) + rows.reduce((s, r) => s + r.getBoundingClientRect().height, 0);
        return {
          rowCount: rows.length,
          clientHeight: list?.clientHeight ?? 0,
          scrollHeight: list?.scrollHeight ?? 0,
          natural: +natural.toFixed(1),
          hasFade: !!document.querySelector("[data-outbox-fade]"),
        };
      });
      if (outboxCompact.rowCount !== 2 || outboxCompact.scrollHeight > outboxCompact.clientHeight + 1 || Math.abs(outboxCompact.clientHeight - outboxCompact.natural) > 2 || outboxCompact.hasFade) {
        fail("outbox.compact", outboxCompact, "2 outbox rows fit naturally with no scroll or fade");
      }

      await page.goto(`${base}ui-audit/index.html?fixture=queued-list&mode=outbox&count=16&paused=1&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-outbox-list] [data-outbox-row]", { timeout: 5_000 });
      await page.waitForTimeout(80);
      const outboxTop = await page.evaluate(() => {
        const list = document.querySelector("[data-outbox-list]");
        const header = list?.querySelector("[data-outbox-header]");
        const warning = list?.querySelector(":scope > [data-outbox-warning]");
        const rows = list ? [...list.querySelectorAll(":scope > [data-outbox-row]")] : [];
        const fade = document.querySelector("[data-outbox-fade]");
        const ls = list ? getComputedStyle(list) : null;
        return {
          rowCount: rows.length,
          clientHeight: list?.clientHeight ?? 0,
          scrollHeight: list?.scrollHeight ?? 0,
          overflowX: ls?.overflowX ?? null,
          overflowY: ls?.overflowY ?? null,
          overscrollY: ls?.overscrollBehaviorY ?? null,
          headerH: header ? +header.getBoundingClientRect().height.toFixed(1) : 0,
          warningSticky: warning ? getComputedStyle(warning).position : null,
          hasFade: !!fade,
          fadePointerEvents: fade ? getComputedStyle(fade).pointerEvents : null,
          docOverflow: { sw: document.documentElement.scrollWidth, cw: document.documentElement.clientWidth },
        };
      });
      await checkVisuals("outbox-many", { docOverflow: outboxTop.docOverflow, queue: null }, "[data-outbox-list], [data-outbox-list] *");
      if (
        outboxTop.rowCount !== 16 ||
        outboxTop.overflowX !== "hidden" ||
        !["auto", "scroll"].includes(outboxTop.overflowY ?? "") ||
        outboxTop.overscrollY !== "contain" ||
        outboxTop.clientHeight > maxCap ||
        outboxTop.scrollHeight <= outboxTop.clientHeight ||
        outboxTop.headerH > 30 ||
        outboxTop.warningSticky === "sticky" ||
        !outboxTop.hasFade ||
        outboxTop.fadePointerEvents !== "none"
      ) {
        fail("outbox.many", { outboxTop, maxCap }, "capped scrollable outbox with single-line sticky header (<=30px), non-sticky warning, and pointer-events:none fade");
      }
      await page.evaluate(() => {
        const list = document.querySelector("[data-outbox-list]");
        if (list) list.scrollTop = list.scrollHeight;
      });
      await page.waitForTimeout(80);
      const outboxBottom = await page.evaluate(() => {
        const list = document.querySelector("[data-outbox-list]");
        const header = list?.querySelector("[data-outbox-header]");
        const warning = list?.querySelector(":scope > [data-outbox-warning]");
        const lTop = list?.getBoundingClientRect().top ?? 0;
        const hTop = header?.getBoundingClientRect().top ?? 0;
        const wBottom = warning?.getBoundingClientRect().bottom ?? 0;
        return {
          headerPinnedDelta: +(hTop - lTop).toFixed(1),
          warningScrolledOut: wBottom <= lTop + 30,
          hasFade: !!document.querySelector("[data-outbox-fade]"),
        };
      });
      if (Math.abs(outboxBottom.headerPinnedDelta) > 1 || !outboxBottom.warningScrolledOut || outboxBottom.hasFade) {
        fail("outbox.bottom", outboxBottom, "sticky header pinned, warning scrolled away, fade cleared at bottom");
      }
      await page.locator("[data-outbox-list] > [data-outbox-row]").last().locator('button[title="remove from queue"]').click();
      await page.waitForFunction(() => (window.__outboxRemoved ?? []).includes("out-16"), undefined, { timeout: 5_000 });

      results.push({ ...scope, compact, fullTop, mid, atBottom, wheelCheck, backTop, withNotice, shortVp, splitCol, outboxCompact, outboxTop, outboxBottom });
    } finally {
      await page.close();
    }
  };
}
