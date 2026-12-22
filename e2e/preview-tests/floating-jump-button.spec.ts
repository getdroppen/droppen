import { devices, expect, test, type Page } from "@playwright/test";

// Browser verification for the floating jump-to-newest button and top-center
// first-unread pill across Chromium and WebKit, on both 390 touch mobile and
// 1440 desktop viewports.

const MAIN_ROUTE = "/sessions/acp/sess-jump-main";
const APPROVALS_ROUTE = "/sessions/acp/sess-jump-approvals";
const UNREAD_ROUTE = "/sessions/acp/sess-jump-unread";
const SPLIT_ROUTE = "/screens/scr-jump-split-3";

const { defaultBrowserType: _dropPixel, ...pixelEmulation } = devices["Pixel 7"];

interface Rect {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

function rectsOverlap(a: Rect, b: Rect, tol = 0.5): boolean {
  return a.left < b.right - tol && a.right > b.left + tol && a.top < b.bottom - tol && a.bottom > b.top + tol;
}

async function openHarness(page: Page, route: string, extra = ""): Promise<void> {
  await page.goto(
    `/test/playwright/floating-jump-preview.html?theme=light&lang=en&route=${encodeURIComponent(route)}${extra}`,
  );
  await expect(page.locator(".transcript-scroll").first()).toBeVisible({ timeout: 15_000 });
  await expect(page.locator("[data-ti]").first()).toBeVisible({ timeout: 15_000 });
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
}

async function scrollTranscript(page: Page, top: number, index = 0): Promise<void> {
  await page.evaluate(
    ({ top: nextTop, idx }) => {
      const scroller = document.querySelectorAll<HTMLElement>(".transcript-scroll")[idx];
      if (!scroller) return;
      scroller.scrollTop = nextTop;
      scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
    },
    { top, idx: index },
  );
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
}

function registerSharedViewportSuite(kind: "mobile-touch" | "desktop"): void {
  const isMobile = kind === "mobile-touch";

  test("scroll layout invariance, surface/size/alignment, click-through 20px beside, and single-click return", async ({
    page,
  }) => {
    await openHarness(page, MAIN_ROUTE);
    const jumpBtn = page.locator('button[aria-label="jump to the newest messages"]');
    await expect(jumpBtn).toHaveCount(0);

    // 1. Capture scroller clientHeight at bottom before button appears.
    const beforeMetrics = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
      const rows = [...scroller.querySelectorAll<HTMLElement>("[data-ti]")];
      const lastRow = rows[rows.length - 1]!;
      return {
        clientHeight: scroller.clientHeight,
        scrollHeight: scroller.scrollHeight,
        scrollTop: scroller.scrollTop,
        lastRowRect: lastRow.getBoundingClientRect().toJSON(),
      };
    });
    expect(beforeMetrics.scrollHeight).toBeGreaterThan(beforeMetrics.clientHeight + 400);

    // 2. Scroll up to a fixed offset -> jump button appears, clientHeight & scrollTop stay identical.
    const targetScrollTop = Math.max(0, Math.round(beforeMetrics.scrollTop - 600));
    await scrollTranscript(page, targetScrollTop);
    await expect(jumpBtn).toBeVisible();

    const shownMetrics = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
      const btn = document.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
      const band = btn.closest<HTMLElement>("[data-composer-band]")!;
      const card = document.querySelector<HTMLElement>("[data-composer-tray], [data-composer]")!;
      const dock = card.closest<HTMLElement>(".pb-safe")!;
      const rail = document.querySelector<HTMLElement>("[data-input-rail]");
      const btnRect = btn.getBoundingClientRect();
      const bandRect = band.getBoundingClientRect();
      const cardRect = card.getBoundingClientRect();
      const dockRect = dock.getBoundingClientRect();
      const st = getComputedStyle(btn);
      const afterSt = getComputedStyle(btn, "::after");
      const hitBeside = document.elementFromPoint(btnRect.left - 20, btnRect.top + btnRect.height / 2);
      const hitNearEdge = document.elementFromPoint(btnRect.left - 3, btnRect.top + btnRect.height / 2);
      return {
        clientHeight: scroller.clientHeight,
        scrollTop: scroller.scrollTop,
        btnRect: btnRect.toJSON() as Rect,
        bandRect: bandRect.toJSON() as Rect,
        cardRect: cardRect.toJSON() as Rect,
        dockRect: dockRect.toJSON() as Rect,
        railRect: rail ? (rail.getBoundingClientRect().toJSON() as Rect) : null,
        radius: st.borderTopLeftRadius,
        bg: st.backgroundColor,
        shadow: st.boxShadow,
        touchAction: st.touchAction,
        bandPointerEvents: getComputedStyle(band).pointerEvents,
        afterContent: afterSt.content,
        afterWidth: Number.parseFloat(afterSt.width) || 0,
        afterHeight: Number.parseFloat(afterSt.height) || 0,
        besideInsideBand: Boolean(hitBeside && band.contains(hitBeside)),
        besideInsideScroller: Boolean(hitBeside && scroller.contains(hitBeside)),
        nearEdgeHitsBtn: Boolean(hitNearEdge && (hitNearEdge === btn || btn.contains(hitNearEdge))),
      };
    });

    // Zero layout height shift and zero scrollTop jump when the button appears.
    expect(shownMetrics.clientHeight).toBe(beforeMetrics.clientHeight);
    expect(shownMetrics.scrollTop).toBe(targetScrollTop);

    // Visual surface & geometry: 8px above composer dock, right-aligned with composer card.
    expect(shownMetrics.radius).toBe("6px");
    expect(shownMetrics.shadow).not.toBe("none");
    expect(shownMetrics.bg).not.toBe("rgba(0, 0, 0, 0)");
    expect(shownMetrics.touchAction).toBe("none");
    expect(shownMetrics.bandPointerEvents).toBe("none");
    expect(Math.abs(shownMetrics.dockRect.top - shownMetrics.btnRect.bottom - 8)).toBeLessThanOrEqual(1);
    expect(Math.abs(shownMetrics.btnRect.right - shownMetrics.cardRect.right)).toBeLessThanOrEqual(1);
    expect(Math.abs(shownMetrics.bandRect.bottom - shownMetrics.dockRect.top)).toBeLessThanOrEqual(1);

    const expectedSize = isMobile ? 36 : 28;
    expect(Math.abs(shownMetrics.btnRect.width - expectedSize)).toBeLessThanOrEqual(1);
    expect(Math.abs(shownMetrics.btnRect.height - expectedSize)).toBeLessThanOrEqual(1);
    if (isMobile) {
      expect(shownMetrics.afterWidth).toBeGreaterThanOrEqual(43.5);
      expect(shownMetrics.afterHeight).toBeGreaterThanOrEqual(43.5);
      expect(shownMetrics.nearEdgeHitsBtn).toBe(true);
    }

    // Never overlaps composer dock or input rail.
    expect(rectsOverlap(shownMetrics.btnRect, shownMetrics.dockRect)).toBe(false);
    if (shownMetrics.railRect) {
      expect(rectsOverlap(shownMetrics.btnRect, shownMetrics.railRect)).toBe(false);
    }

    // 20px to the left of the button reaches the transcript content underneath (pointer-events pass-through).
    expect(shownMetrics.besideInsideBand).toBe(false);
    expect(shownMetrics.besideInsideScroller).toBe(true);

    // 3. Touch drag (40px) and pointercancel must NOT jump; in-place tap/click jumps once and intercepts click-through.
    if (isMobile) {
      const gestureCheck = await page.evaluate(() => {
        const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
        const btn = document.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
        const r = btn.getBoundingClientRect();
        const cx = r.left + r.width / 2;
        const cy = r.top + r.height / 2;
        const startTop = scroller.scrollTop;

        // 3a. Touch pointerdown + 40px upward drag + pointerup: must NOT jump.
        btn.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 21, button: 0, clientX: cx, clientY: cy }));
        const topAfterDown = scroller.scrollTop;
        btn.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 21, button: 0, clientX: cx, clientY: cy - 40 }));
        const topAfterDrag = scroller.scrollTop;

        // 3b. Touch pointerdown + pointercancel: must NOT jump.
        btn.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 22, button: 0, clientX: cx, clientY: cy }));
        btn.dispatchEvent(new PointerEvent("pointercancel", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 22 }));
        btn.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 22, button: 0, clientX: cx, clientY: cy }));
        const topAfterCancel = scroller.scrollTop;

        return {
          startTop,
          topAfterDown,
          topAfterDrag,
          topAfterCancel,
          stillMounted: document.body.contains(btn),
        };
      });
      expect(gestureCheck.topAfterDown).toBe(gestureCheck.startTop);
      expect(gestureCheck.topAfterDrag).toBe(gestureCheck.startTop);
      expect(gestureCheck.topAfterCancel).toBe(gestureCheck.startTop);
      expect(gestureCheck.stillMounted).toBe(true);

      // 3c. Touch tap during trailing momentum jumps once and intercepts synthesized follow-up click-through.
      const clickThrough = await page.evaluate(() => {
        const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
        const btn = document.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
        const r = btn.getBoundingClientRect();
        const cx = r.left + r.width / 2;
        const cy = r.top + r.height / 2;
        scroller.scrollTop = Math.max(0, scroller.scrollTop - 40);
        scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
        scroller.dispatchEvent(new Event("touchmove", { bubbles: true }));

        let exposedClicks = 0;
        const onScrollerClick = () => { exposedClicks += 1; };
        scroller.addEventListener("click", onScrollerClick);

        btn.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 23, button: 0, clientX: cx, clientY: cy }));
        btn.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 23, button: 0, clientX: cx + 2, clientY: cy - 2 }));
        // Synthesized click landing on the newly exposed transcript at the same coordinates must be suppressed.
        const exposed = document.elementFromPoint(cx, cy) ?? scroller;
        exposed.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1, clientX: cx, clientY: cy }));
        scroller.removeEventListener("click", onScrollerClick);
        return { exposedClicks };
      });
      expect(clickThrough.exposedClicks).toBe(0);
      await expect(jumpBtn).toHaveCount(0);

      // 3d. Real end-to-end touch tap (`jumpBtn.tap()`): exercises browser pointer capture,
      // `touch-action: none`, pointerup, and native follow-up click suppression without click-through.
      await page.waitForTimeout(250);
      await scrollTranscript(page, targetScrollTop);
      await expect(jumpBtn).toBeVisible();
      await page.evaluate(() => {
        const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
        (window as unknown as { __realTapClicks?: number }).__realTapClicks = 0;
        const onClick = () => {
          (window as unknown as { __realTapClicks: number }).__realTapClicks += 1;
        };
        scroller.addEventListener("click", onClick);
        (window as unknown as { __cleanupRealTap?: () => void }).__cleanupRealTap = () =>
          scroller.removeEventListener("click", onClick);
      });
      await jumpBtn.tap();
      await expect(jumpBtn).toHaveCount(0);
      const realTapClicks = await page.evaluate(() => {
        (window as unknown as { __cleanupRealTap?: () => void }).__cleanupRealTap?.();
        return (window as unknown as { __realTapClicks?: number }).__realTapClicks ?? -1;
      });
      expect(realTapClicks).toBe(0);
    } else {
      // Desktop: keyboard Enter returns to bottom, then (past JUMP_GRACE_MS) scroll up again and mouse click returns to bottom.
      await jumpBtn.focus();
      await page.keyboard.press("Enter");
      await expect(jumpBtn).toHaveCount(0);
      await page.waitForTimeout(250);
      await scrollTranscript(page, targetScrollTop);
      await expect(jumpBtn).toBeVisible();
      await jumpBtn.click();
    }
    await expect(jumpBtn).toHaveCount(0);

    const landed = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
      return {
        clientHeight: scroller.clientHeight,
        bottomGap: Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight),
      };
    });
    expect(landed.clientHeight).toBe(beforeMetrics.clientHeight);
    expect(landed.bottomGap).toBeLessThanOrEqual(2);
  });

  test("clears activity bar, pending permissions, server queue, toast, and download transfers", async ({ page }) => {
    await openHarness(page, APPROVALS_ROUTE);
    const jumpBtn = page.locator('button[aria-label="jump to the newest messages"]');
    await scrollTranscript(page, 0);
    await expect(jumpBtn).toBeVisible();

    await page.evaluate(() => {
      window.__floatingJump?.showToast("Verification notice active.");
      window.__floatingJump?.startDownload("verification-bundle.tar.gz", 1_400_000, 3_200_000);
    });
    await expect(page.locator('[data-testid="setup-toast"]')).toBeVisible();
    await expect(page.locator('[data-testid="blob-transfers"]')).toBeVisible();
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

    const geom = await page.evaluate(() => {
      const rectOf = (sel: string): Rect | null => {
        const el = document.querySelector<HTMLElement>(sel);
        return el ? (el.getBoundingClientRect().toJSON() as Rect) : null;
      };
      return {
        jump: rectOf('button[aria-label="jump to the newest messages"]'),
        band: rectOf("[data-composer-band]"),
        activity: rectOf("[data-activity-bar]"),
        perms: rectOf("[data-permissions-dock]"),
        queue: rectOf("[data-server-queue]"),
        composer: rectOf("[data-composer]"),
        dock: rectOf(".pb-safe:has([data-composer])"),
        toast: rectOf('[data-testid="setup-toast"]'),
        transfers: rectOf('[data-testid="blob-transfers"]'),
      };
    });

    expect(geom.jump).toBeTruthy();
    expect(geom.dock).toBeTruthy();
    expect(geom.activity).toBeTruthy();
    expect(geom.perms).toBeTruthy();
    expect(geom.queue).toBeTruthy();
    expect(geom.toast).toBeTruthy();
    expect(geom.transfers).toBeTruthy();

    expect(rectsOverlap(geom.jump!, geom.dock!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.activity!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.perms!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.queue!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.composer!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.toast!)).toBe(false);
    expect(rectsOverlap(geom.jump!, geom.transfers!)).toBe(false);
    // Toast & transfers sit strictly above the jump button.
    expect(geom.toast!.bottom).toBeLessThanOrEqual(geom.jump!.top + 0.5);
    expect(geom.transfers!.bottom).toBeLessThanOrEqual(geom.toast!.top + 0.5);

    // On a compressed 520px mobile viewport, safe-center clamping keeps the first line of a multi-line toast visible.
    if (isMobile) {
      await page.evaluate(() => {
        window.__floatingJump?.clearDownloads();
        window.__floatingJump?.showToast(
          "First line must remain visible when the viewport shrinks under a soft keyboard and a tall bottom dock with approvals, queue, and touch jump button.",
        );
      });
      await page.setViewportSize({ width: 390, height: 520 });
      await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
      const clamped = await page.evaluate(() => {
        const toast = document.querySelector<HTMLElement>('[data-testid="setup-toast"]')!;
        const span = toast.querySelector("span")!;
        const textNode = span.firstChild!;
        const range = document.createRange();
        range.setStart(textNode, 0);
        range.setEnd(textNode, Math.min(10, textNode.textContent?.length ?? 0));
        const firstLine = range.getBoundingClientRect();
        const tr = toast.getBoundingClientRect();
        return {
          toastTop: +tr.top.toFixed(1),
          toastHeight: +tr.height.toFixed(1),
          toastScrollHeight: toast.scrollHeight,
          toastScrollTop: toast.scrollTop,
          firstLineTop: +firstLine.top.toFixed(1),
          alignItems: getComputedStyle(toast).alignItems,
        };
      });
      expect(clamped.toastTop).toBeGreaterThanOrEqual(-0.5);
      expect(clamped.toastScrollHeight).toBeGreaterThan(clamped.toastHeight);
      expect(clamped.toastScrollTop).toBe(0);
      expect(clamped.firstLineTop).toBeGreaterThanOrEqual(clamped.toastTop - 0.5);
    }
  });

  test("at bottom with first-unread pill, zero floating controls intersect the newest row, search bar, or background-task strip", async ({
    page,
  }) => {
    await openHarness(page, UNREAD_ROUTE, "&bg=1");
    const firstUnreadBtn = page.locator('[data-first-unread-overlay] button[aria-label="jump to the first unread message"]');
    await expect(firstUnreadBtn).toBeVisible();
    await expect(page.locator('button[aria-label="jump to the newest messages"]')).toHaveCount(0);

    // Open in-session search bar too, verifying first-unread sits below both search bar and background-task strip.
    await page.locator('header button[aria-label="search in this session"]').click();
    await expect(page.locator("[data-session-search-input]")).toBeVisible();

    // Ensure the scroller sits truly at maxScrollTop (bypassing open-landing `rowStartAtTop` top-row alignment).
    await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
      scroller.scrollTop = scroller.scrollHeight;
      scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
    });
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

    const check = await page.evaluate(() => {
      const scroller = document.querySelector<HTMLElement>(".transcript-scroll")!;
      const rows = [...scroller.querySelectorAll<HTMLElement>("[data-ti]")];
      const lastRow = rows[rows.length - 1]!;
      const overlay = document.querySelector<HTMLElement>("[data-first-unread-overlay]")!;
      const pill = overlay.querySelector<HTMLElement>("[data-first-unread]")!;
      const bgPanel = document.querySelector<HTMLElement>("[data-background-panel]")!;
      const searchBar = document.querySelector<HTMLElement>("[data-session-search-input]")!.closest<HTMLElement>("div.border-b")!;
      const scrollerRect = scroller.getBoundingClientRect();
      return {
        bottomGap: Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight),
        scrollerRect: scrollerRect.toJSON() as Rect,
        lastRowRect: lastRow.getBoundingClientRect().toJSON() as Rect,
        pillRect: pill.getBoundingClientRect().toJSON() as Rect,
        bgRect: bgPanel.getBoundingClientRect().toJSON() as Rect,
        searchRect: searchBar.getBoundingClientRect().toJSON() as Rect,
        scrollerTop: scrollerRect.top,
        scrollerCenter: scrollerRect.left + scrollerRect.width / 2,
        pillShadow: getComputedStyle(pill).boxShadow,
        overlayPointerEvents: getComputedStyle(overlay).pointerEvents,
        hasBand: document.querySelector("[data-composer-band]") !== null,
      };
    });

    // Stopped truly at bottom (<= 1px gap): last row is completely visible and unobstructed, with no bottom band mounted.
    expect(check.bottomGap).toBeLessThanOrEqual(1);
    expect(check.lastRowRect.top).toBeGreaterThanOrEqual(check.scrollerRect.top - 0.5);
    expect(check.lastRowRect.bottom).toBeLessThanOrEqual(check.scrollerRect.bottom + 0.5);
    expect(check.hasBand).toBe(false);
    expect(rectsOverlap(check.pillRect, check.lastRowRect)).toBe(false);
    // First-unread floats 8px below the top of the transcript (below SearchBar and BackgroundTaskPanel, never overlapping them).
    expect(rectsOverlap(check.pillRect, check.searchRect)).toBe(false);
    expect(rectsOverlap(check.pillRect, check.bgRect)).toBe(false);
    expect(Math.abs(check.pillRect.top - (check.scrollerTop + 8))).toBeLessThanOrEqual(1);
    const pillCenter = check.pillRect.left + check.pillRect.width / 2;
    expect(Math.abs(pillCenter - check.scrollerCenter)).toBeLessThanOrEqual(2);
    expect(check.pillShadow).not.toBe("none");
    expect(check.overlayPointerEvents).toBe("none");
  });
}

test.describe("mobile 390 touch (WebKit)", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "mobile-webkit");
  });
  registerSharedViewportSuite("mobile-touch");
});

test.describe("mobile 390 touch (Chromium)", () => {
  test.use({
    ...pixelEmulation,
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    locale: "en-US",
  });
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium");
  });
  registerSharedViewportSuite("mobile-touch");
});

test.describe("desktop 1440 (Chromium)", () => {
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "desktop-chromium");
  });
  registerSharedViewportSuite("desktop");

  test("three-pane split keeps each jump button inside its own pane and aligned with its composer", async ({ page }) => {
    await openHarness(page, SPLIT_ROUTE);
    await expect(page.locator(".transcript-scroll")).toHaveCount(3);
    for (let i = 0; i < 3; i++) {
      await scrollTranscript(page, 0, i);
    }
    const buttons = page.locator('button[aria-label="jump to the newest messages"]');
    await expect(buttons).toHaveCount(3);

    const panes = await page.evaluate(() => {
      const scrollers = [...document.querySelectorAll<HTMLElement>(".transcript-scroll")];
      return scrollers.map((scroller) => {
        const wrapper = scroller.parentElement!;
        const pane = wrapper.closest<HTMLElement>("[data-pane-id]") ?? scroller.closest<HTMLElement>(".flex-col")!;
        const btn = wrapper.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
        const composer = pane.querySelector<HTMLElement>("[data-composer-tray], [data-composer]")!;
        return {
          scrollerRect: scroller.getBoundingClientRect().toJSON() as Rect,
          btnRect: btn.getBoundingClientRect().toJSON() as Rect,
          composerRect: composer.getBoundingClientRect().toJSON() as Rect,
        };
      });
    });

    for (const pane of panes) {
      expect(pane.btnRect.left).toBeGreaterThanOrEqual(pane.scrollerRect.left - 0.5);
      expect(pane.btnRect.right).toBeLessThanOrEqual(pane.scrollerRect.right + 0.5);
      expect(pane.btnRect.top).toBeGreaterThanOrEqual(pane.scrollerRect.top - 0.5);
      expect(pane.btnRect.bottom).toBeLessThanOrEqual(pane.scrollerRect.bottom + 0.5);
      expect(Math.abs(pane.btnRect.right - pane.composerRect.right)).toBeLessThanOrEqual(1);
    }
  });
});

test.describe("desktop 1440 (WebKit)", () => {
  test.use({
    viewport: { width: 1440, height: 1000 },
    deviceScaleFactor: 1,
    hasTouch: false,
    isMobile: false,
    locale: "en-US",
  });
  test.beforeEach(({}, testInfo) => {
    test.skip(testInfo.project.name !== "mobile-webkit");
  });
  registerSharedViewportSuite("desktop");
});
