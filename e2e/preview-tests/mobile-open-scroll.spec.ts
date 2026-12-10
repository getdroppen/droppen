import { expect, test, type Page } from "@playwright/test";

const SHOT_DIR = process.env.SCROLL_SHOT_DIR ?? "";

interface ScrollStats {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  bottomGap: number;
  jumpVisible: boolean;
  loadingEarlierVisible: boolean;
  cachedBannerVisible: boolean;
  firstUnreadText: string | null;
  boundaryText: string | null;
  firstVisibleIndex: number | null;
  lastVisibleIndex: number | null;
}

async function readScrollStats(page: Page): Promise<ScrollStats> {
  return page.evaluate(() => {
    const el = document.querySelector<HTMLElement>(".transcript-scroll");
    if (!el) {
      return {
        scrollTop: -1,
        scrollHeight: 0,
        clientHeight: 0,
        bottomGap: -1,
        jumpVisible: false,
        loadingEarlierVisible: false,
        cachedBannerVisible: false,
        firstUnreadText: null,
        boundaryText: null,
        firstVisibleIndex: null,
        lastVisibleIndex: null,
      };
    }
    const bottomGap = Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
    const jumpBtn = document.querySelector<HTMLButtonElement>('button[aria-label*="最新"], button[aria-label*="newest"]');
    const jumpVisible = Boolean(jumpBtn && !jumpBtn.classList.contains("invisible") && !jumpBtn.hasAttribute("inert"));
    const bodyText = document.body.innerText;
    const loadingEarlierVisible = bodyText.includes("正在加载更早的历史记录") || bodyText.includes("loading earlier history");
    const cachedBannerVisible = bodyText.includes("正在显示这台设备上保存的副本") || bodyText.includes("showing the copy saved");
    const unreadEl = document.querySelector<HTMLElement>("[data-first-unread]");
    const boundaryEl = document.querySelector<HTMLElement>('[data-window-boundary="top"]');

    const scRect = el.getBoundingClientRect();
    const rows = Array.from(el.querySelectorAll<HTMLElement>("[data-ti]"));
    let firstVisibleIndex: number | null = null;
    let lastVisibleIndex: number | null = null;
    for (const row of rows) {
      const r = row.getBoundingClientRect();
      if (r.height <= 0) continue;
      if (r.bottom > scRect.top + 1 && r.top < scRect.bottom - 1) {
        const idx = Number(row.getAttribute("data-ti"));
        if (Number.isInteger(idx)) {
          if (firstVisibleIndex === null) firstVisibleIndex = idx;
          lastVisibleIndex = idx;
        }
      }
    }

    return {
      scrollTop: Math.round(el.scrollTop),
      scrollHeight: Math.round(el.scrollHeight),
      clientHeight: Math.round(el.clientHeight),
      bottomGap: Math.round(bottomGap),
      jumpVisible,
      loadingEarlierVisible,
      cachedBannerVisible,
      firstUnreadText: unreadEl?.textContent?.trim() ?? null,
      boundaryText: boundaryEl?.textContent?.trim() ?? null,
      firstVisibleIndex,
      lastVisibleIndex,
    };
  });
}

async function readMetrics(page: Page) {
  return page.evaluate(() => window.__cachedScrollMetrics!);
}

async function maybeShot(page: Page, name: string): Promise<void> {
  if (!SHOT_DIR) return;
  await page.screenshot({ path: `${SHOT_DIR}/${name}.png` });
}

/** Yield two animation frames so scroll/layout effects settle without arbitrary sleeps. */
async function waitFrames(page: Page, count = 2): Promise<void> {
  await page.evaluate(
    (n) =>
      new Promise<void>((resolve) => {
        let left = n;
        const step = () => {
          left -= 1;
          if (left <= 0) resolve();
          else requestAnimationFrame(step);
        };
        requestAnimationFrame(step);
      }),
    count,
  );
}

test.describe("cached-copy open & live sync scroll discipline", () => {
  test("cached copy (1287) -> delayed live delta (1350) stays pinned, defers seen until live, and anchors manual loadEarlier", async ({
    page,
  }, testInfo) => {
    const isMobile = testInfo.project.name === "mobile-webkit";
    const delayMs = 2500;
    await page.goto(
      `/test/playwright/cached-acp-preview.html?mode=delta&delay=${delayMs}&historyDelay=250&theme=dark&lang=zh-CN&route=/sessions`,
    );

    const sessionLink = page.getByText("Refactor the parser module").first();
    await expect(sessionLink).toBeVisible();
    await sessionLink.click();

    // Wait for the cached copy transcript to mount with the 100/1287 window.
    await expect(page.locator(".transcript-scroll")).toBeVisible();
    await expect(page.locator('[data-window-boundary="top"]')).toContainText("100/1287");
    await expect(page.getByText("正在显示这台设备上保存的副本")).toBeVisible();

    // Wait >450ms (past useReportSeen's 300ms debounce) while still in cached phase.
    await page.waitForTimeout(500);
    const cachedStats = await readScrollStats(page);
    const cachedMetrics = await readMetrics(page);
    await maybeShot(page, `${testInfo.project.name}-delta-phase1-cached`);

    // 1. rowStartAtTop must NOT pull the viewport off the bottom during cached open.
    expect(cachedStats.bottomGap, `cached open bottomGap should stay < 80px (stats=${JSON.stringify(cachedStats)})`).toBeLessThan(80);
    expect(cachedStats.jumpVisible, "jump-to-bottom button must not appear on initial open").toBe(false);
    expect(cachedStats.loadingEarlierVisible, "loadEarlier must not fire spontaneously on open").toBe(false);
    expect(cachedMetrics.historyCalls.length, "no spontaneous /history call during cached open").toBe(0);

    // 2. useReportSeen must NOT fire POST /seen while displaying the cached copy.
    expect(
      cachedMetrics.seenCalls.filter((c) => c.phase === "cached").length,
      `expected 0 /seen calls while cached (got ${JSON.stringify(cachedMetrics.seenCalls)})`,
    ).toBe(0);

    // 3. Even if a tiny upward scroll jitter happens during the 2.5s cached wait
    // (simulating a finger resting on mobile glass), cached->live re-pins to bottom
    // because the user has not deliberately browsed far into history.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll");
      if (el && el.scrollTop > 10) {
        el.scrollTop = Math.max(0, el.scrollTop - 12);
      }
    });
    await waitFrames(page);

    // Wait for live delta (1287 -> 1350) to arrive after the 2.5s delay and settle.
    await expect(page.getByText("正在显示这台设备上保存的副本")).toBeHidden({ timeout: 8_000 });
    await expect(page.locator('[data-ti="1349"]')).toBeAttached({ timeout: 5_000 });
    await expect
      .poll(async () => (await readMetrics(page)).seenCalls.filter((c) => c.phase === "live").length, { timeout: 5_000 })
      .toBeGreaterThanOrEqual(1);
    await waitFrames(page);

    const liveStats = await readScrollStats(page);
    const liveMetrics = await readMetrics(page);
    await maybeShot(page, `${testInfo.project.name}-delta-phase2-live`);

    expect(liveStats.bottomGap, `after cached->live delta, viewport must be at live bottom (stats=${JSON.stringify(liveStats)})`).toBeLessThan(80);
    expect(liveStats.jumpVisible, "jump-to-bottom button must stay hidden after live sync").toBe(false);
    expect(liveStats.lastVisibleIndex, "newest message (1349) must be visible in viewport").toBe(1349);

    // Seen MUST have fired once live settled, and first-unread must offer the 4 unread messages.
    expect(liveMetrics.seenCalls.filter((c) => c.phase === "live").length).toBeGreaterThanOrEqual(1);
    expect(liveMetrics.seenCalls.filter((c) => c.phase === "cached").length).toBe(0);
    if (isMobile) {
      await expect(page.locator("[data-first-unread]")).toContainText("4");
    }

    // 4. User manually scrolls up to trigger loadEarlier; viewport anchor must not jump.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      // Scroll into the top half first (away from <120), settle, then trigger <120.
      el.scrollTop = Math.min(300, Math.max(160, Math.floor(el.scrollHeight * 0.25)));
    });
    await waitFrames(page, 3);

    // Now scroll to top (<120px) to trigger loadEarlier and immediately capture the visible anchor.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      el.scrollTop = 40;
    });
    const anchorBefore = await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      const scTop = el.getBoundingClientRect().top;
      for (const row of Array.from(el.querySelectorAll<HTMLElement>("[data-ti]"))) {
        const r = row.getBoundingClientRect();
        if (r.height > 0 && r.bottom > scTop + 10) {
          return { index: Number(row.getAttribute("data-ti")), offsetTop: r.top - scTop };
        }
      }
      return null;
    });
    expect(anchorBefore).not.toBeNull();

    // Wait for earlier history page (100 more items) to prepend into the window.
    await expect(page.locator('[data-window-boundary="top"]')).toContainText(/263\/1350|200\/1350/, { timeout: 6_000 });
    await waitFrames(page, 3);

    const anchorAfter = await page.evaluate((idx) => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      const scTop = el.getBoundingClientRect().top;
      const row = el.querySelector<HTMLElement>(`[data-ti="${idx}"]`);
      if (!row) return null;
      return { offsetTop: row.getBoundingClientRect().top - scTop };
    }, anchorBefore!.index);
    await maybeShot(page, `${testInfo.project.name}-delta-phase3-earlier`);

    expect(anchorAfter, "anchored row must still be mounted after prepend").not.toBeNull();
    expect(
      Math.abs(anchorAfter!.offsetTop - anchorBefore!.offsetTop),
      `viewport jumped on loadEarlier: before=${anchorBefore!.offsetTop}, after=${anchorAfter!.offsetTop}`,
    ).toBeLessThanOrEqual(3);
  });

  test("cached copy (prefixFp=null) -> delayed live snapshot (1250..1350) lands at live bottom even if unpinned during cached wait", async ({
    page,
  }, testInfo) => {
    await page.goto(
      `/test/playwright/cached-acp-preview.html?mode=snapshot&delay=2500&historyDelay=250&theme=dark&lang=zh-CN&route=/sessions`,
    );

    await page.getByText("Rewrite syntax error formatter").first().click();
    await expect(page.locator(".transcript-scroll")).toBeVisible();
    await expect(page.locator('[data-window-boundary="top"]')).toContainText("100/1287");
    await waitFrames(page, 3);

    // Even if the user scrolled far up during the cached wait (e.g. to index ~1190,
    // which will NOT exist inside the live snapshot [1250..1350)), snapshot replacement
    // must NOT drop them at scrollTop = 0 with 100 messages piled underneath.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      el.scrollTop = 10;
    });
    await waitFrames(page, 3);

    await expect(page.getByText("正在显示这台设备上保存的副本")).toBeHidden({ timeout: 8_000 });
    await expect(page.locator('[data-ti="1349"]')).toBeAttached({ timeout: 5_000 });
    await expect
      .poll(async () => (await readScrollStats(page)).bottomGap, { timeout: 5_000 })
      .toBeLessThan(80);
    await waitFrames(page);

    const stats = await readScrollStats(page);
    await maybeShot(page, `${testInfo.project.name}-snapshot-live`);

    expect(stats.bottomGap, `snapshot fallback must land at bottom (stats=${JSON.stringify(stats)})`).toBeLessThan(80);
    expect(stats.lastVisibleIndex).toBe(1349);
    expect(stats.jumpVisible).toBe(false);
  });

  test("SavedScroll is discarded when new messages arrive while away, and preserved when session is unchanged", async ({
    page,
  }, testInfo) => {
    // Only mobile has the back button in the header; desktop uses sidebar navigation.
    const isMobile = testInfo.project.name === "mobile-webkit";
    await page.goto(
      `/test/playwright/cached-acp-preview.html?mode=delta&delay=200&historyDelay=100&theme=dark&lang=zh-CN&route=/sessions`,
    );

    await page.getByText("Refactor the parser module").first().click();
    await expect(page.locator('[data-ti="1349"]')).toBeAttached({ timeout: 6_000 });
    await expect(page.getByText("正在显示这台设备上保存的副本")).toBeHidden({ timeout: 6_000 });
    await waitFrames(page, 3);

    // Scroll far up into history (unpinned) and let the 150ms anchor timer settle.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll")!;
      el.scrollTop = Math.max(200, Math.floor(el.scrollHeight * 0.25));
    });
    await expect
      .poll(async () => (await readScrollStats(page)).bottomGap, { timeout: 4_000 })
      .toBeGreaterThan(200);
    await page.waitForTimeout(200);

    // Leave the session (saves SavedScroll with stickToBottom=false, endIndex=1350).
    if (isMobile) {
      await page.locator('a[title="返回"], a[title="back"]').first().click();
      await expect(page.getByText("Refactor the parser module").first()).toBeVisible({ timeout: 5_000 });
    } else {
      await page.getByText("Release checklist triage").first().click();
      await waitFrames(page, 3);
    }

    // Part A: Re-enter with NO new messages -> SavedScroll MUST restore the unpinned reading spot.
    await page.getByText("Refactor the parser module").first().click();
    await expect(page.locator(".transcript-scroll")).toBeVisible();
    await expect
      .poll(async () => (await readScrollStats(page)).bottomGap, { timeout: 5_000 })
      .toBeGreaterThan(200);

    // Leave again.
    if (isMobile) {
      await page.locator('a[title="返回"], a[title="back"]').first().click();
      await expect(page.getByText("Refactor the parser module").first()).toBeVisible({ timeout: 5_000 });
    } else {
      await page.getByText("Release checklist triage").first().click();
      await waitFrames(page, 3);
    }

    // Push 12 new messages while away (totalItems 1350 -> 1362).
    const newTotal = await page.evaluate(() => window.__pushLiveMessages!(12));
    expect(newTotal).toBe(1362);
    await waitFrames(page);

    // Part B: Re-enter AFTER new messages arrived -> old SavedScroll must NOT pin user to stale spot.
    await page.getByText("Refactor the parser module").first().click();
    await expect(page.locator('[data-ti="1361"]')).toBeAttached({ timeout: 5_000 });
    await expect
      .poll(async () => (await readScrollStats(page)).bottomGap, { timeout: 5_000 })
      .toBeLessThan(80);
    await waitFrames(page);
    const reopenedFresh = await readScrollStats(page);
    await maybeShot(page, `${testInfo.project.name}-reopen-after-new-messages`);

    expect(
      reopenedFresh.bottomGap,
      `session with new messages must open at live bottom (stats=${JSON.stringify(reopenedFresh)})`,
    ).toBeLessThan(80);
    expect(reopenedFresh.lastVisibleIndex).toBe(1361);
    expect(reopenedFresh.jumpVisible).toBe(false);
  });

  test("local device copy (no fromCopy) leaving and re-entering during cached -> reconnecting backoff withholds /seen until live", async ({
    page,
  }, testInfo) => {
    const isMobile = testInfo.project.name === "mobile-webkit";
    await page.goto(
      `/test/playwright/cached-acp-preview.html?mode=delta&closeOnce=1&delay=2500&historyDelay=250&theme=dark&lang=zh-CN&route=/sessions`,
    );

    await page.getByText("Refactor the parser module").first().click();
    await expect(page.locator(".transcript-scroll")).toBeVisible();
    await expect(page.locator('[data-window-boundary="top"]')).toContainText("100/1287");
    await expect(page.locator('[data-signal="reconnecting"]')).toContainText(/重连中|reconnecting/i, {
      timeout: 5_000,
    });

    // Leave the session and immediately re-enter while still in cached -> reconnecting backoff.
    if (isMobile) {
      await page.locator('a[title="返回"], a[title="back"]').first().click();
      await expect(page.getByText("Refactor the parser module").first()).toBeVisible({ timeout: 5_000 });
    } else {
      await page.getByText("Release checklist triage").first().click();
      await waitFrames(page, 2);
    }
    await page.getByText("Refactor the parser module").first().click();
    await expect(page.locator(".transcript-scroll")).toBeVisible();
    await expect(page.locator('[data-signal="reconnecting"]')).toBeVisible();

    // Wait past useReportSeen's 300ms debounce while still showing the stale device copy.
    await page.waitForTimeout(500);
    const reconnectingStats = await readScrollStats(page);
    const reconnectingMetrics = await readMetrics(page);
    await maybeShot(page, `${testInfo.project.name}-reenter-phase1-reconnecting`);

    expect(
      reconnectingMetrics.seenCalls.filter((c) => c.phase === "cached").length,
      `must not POST /seen after re-entering during cached -> reconnecting (got ${JSON.stringify(reconnectingMetrics.seenCalls)})`,
    ).toBe(0);
    expect(reconnectingMetrics.firstUnreadCalls.length, "must not query /first-unread during cached -> reconnecting").toBe(0);
    expect(reconnectingMetrics.historyCalls.length, "must not auto-fetch /history during cached -> reconnecting").toBe(0);
    expect(reconnectingStats.firstUnreadText, "first-unread pill must not appear on the stale device copy").toBeNull();

    // Apply a tiny 12px upward jitter during reconnecting to verify live re-pins after remount.
    await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>(".transcript-scroll");
      if (el && el.scrollTop > 10) el.scrollTop = Math.max(0, el.scrollTop - 12);
    });
    await waitFrames(page);

    // Wait for backoff retry + live delta to complete.
    await expect(page.locator('[data-signal="reconnecting"]')).toBeHidden({ timeout: 10_000 });
    await expect(page.locator('[data-ti="1349"]')).toBeAttached({ timeout: 5_000 });
    await expect
      .poll(async () => (await readMetrics(page)).seenCalls.filter((c) => c.phase === "live").length, { timeout: 5_000 })
      .toBeGreaterThanOrEqual(1);
    await waitFrames(page);

    const liveStats = await readScrollStats(page);
    const liveMetrics = await readMetrics(page);
    await maybeShot(page, `${testInfo.project.name}-reenter-phase2-live`);

    expect(
      liveStats.bottomGap,
      `after re-entered cached -> reconnecting -> live, viewport must re-pin to live bottom (stats=${JSON.stringify(liveStats)})`,
    ).toBeLessThan(80);
    expect(liveStats.lastVisibleIndex, "newest message (1349) must be visible after live sync").toBe(1349);
    expect(liveStats.jumpVisible, "jump-to-bottom button must stay hidden after live sync").toBe(false);
    expect(liveMetrics.seenCalls.filter((c) => c.phase === "cached").length).toBe(0);
    expect(liveMetrics.seenCalls.filter((c) => c.phase === "live").length).toBe(1);
    if (isMobile) {
      await expect(page.locator("[data-first-unread]")).toContainText("4");
    }
  });
});
