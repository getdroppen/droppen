import { devices, expect, test, type Page } from "@playwright/test";

// Phone bottom safe-area account + quota status line (`.safe-status`):
// - opens to 16px ONLY when `--safe-bottom` is in 30–40px (e.g. 34px portrait
//   home-indicator inset); collapses to 0px and `visibility: hidden` for 0, 21,
//   and 60px (and is removed from the accessibility tree);
// - positioned inside `.pb-safe` at bottom >= 19px and inline margins >= 24px,
//   never overlapping `[data-composer]`;
// - adds 0px to the `.pb-safe` composer container height across all 4 insets
//   (compared to removing the element);
// - pure CSS `flex-wrap: wrap` + 16px `overflow: hidden` across 375, 390, and
//   430px with a very long account name, 3 windows (including `weekly (model a)`),
//   and a tightest window with a multi-day reset time: no item in row 1 is
//   half-clipped, account truncates with ellipsis, the tightest percentage is
//   always visible in row 1, and every wrapped/dropped item sits completely
//   outside the visible clip box;
// - stale healthy readings show `~` in neutral faint with no signal or reset;
// - never mounts on desktop, new-session, chat-home, or read-only sessions;
// - non-interactive (`pointer-events: none`, zero buttons/links/title/live).

const { defaultBrowserType: _ignoredBrowserType, ...iphoneChromiumEmulation } = devices["iPhone 13"];

async function setSafeBottom(page: Page, value: string): Promise<void> {
  await page.evaluate((v) => {
    document.documentElement.style.setProperty("--safe-bottom", v);
  }, value);
  await page.evaluate(
    () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
  );
}

async function openPreviewScenario(page: Page, scenario: string): Promise<void> {
  await page.goto(`/?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function openComposerFixture(page: Page, scenario: string, theme: "light" | "dark" = "light"): Promise<void> {
  await page.goto(`/ui-audit/index.html?fixture=composer&view=session&scenario=${scenario}&theme=${theme}&lang=en`);
  await page.evaluate(() => document.fonts.ready);
  await expect(page.locator("[data-composer]")).toBeVisible({ timeout: 15_000 });
}

function registerMobileSafeStatusTests(): void {
  test("inset gating (0 / 21 / 34 / 60px), geometry, zero layout impact, and a11y hiding", async ({ page }) => {
    await openComposerFixture(page, "safe-status");

    const status = page.locator("[data-composer-safe-status]");
    await expect(status).toHaveCount(1);

    // Non-interactive, no live regions, no title attributes.
    const a11yProps = await status.evaluate((el) => {
      const line = el.querySelector<HTMLElement>("[data-safe-status-line]");
      return {
        pointerEvents: getComputedStyle(el).pointerEvents,
        focusables: el.querySelectorAll("button, a, input, [tabindex]").length,
        titles: el.querySelectorAll("[title]").length + (el.hasAttribute("title") ? 1 : 0),
        liveRegions:
          el.querySelectorAll('[role="status"], [role="alert"], [aria-live]').length +
          (el.hasAttribute("role") || el.hasAttribute("aria-live") ? 1 : 0),
        fontSize: line ? getComputedStyle(line).fontSize : null,
        lineHeight: line ? getComputedStyle(line).lineHeight : null,
      };
    });
    expect(a11yProps.pointerEvents).toBe("none");
    expect(a11yProps.focusables).toBe(0);
    expect(a11yProps.titles).toBe(0);
    expect(a11yProps.liveRegions).toBe(0);
    expect(a11yProps.fontSize).toBe("11px");
    expect(a11yProps.lineHeight).toBe("16px");

    for (const inset of ["0px", "21px", "34px", "60px"]) {
      await setSafeBottom(page, inset);
      const m = await page.evaluate(() => {
        const dock = document.querySelector<HTMLElement>(".pb-safe")!;
        const statusEl = document.querySelector<HTMLElement>("[data-composer-safe-status]")!;
        const lineEl = statusEl.querySelector<HTMLElement>("[data-safe-status-line]")!;
        const composerEl = document.querySelector<HTMLElement>("[data-composer]")!;

        const dockHWith = dock.getBoundingClientRect().height;
        const statusRect = statusEl.getBoundingClientRect();
        const lineRect = lineEl.getBoundingClientRect();
        const composerRect = composerEl.getBoundingClientRect();
        const lineVisibility = getComputedStyle(lineEl).visibility;

        // Compare dock height with the status element removed from DOM (identical to main).
        const parent = statusEl.parentElement!;
        const next = statusEl.nextSibling;
        statusEl.remove();
        const dockHWithout = dock.getBoundingClientRect().height;
        parent.insertBefore(statusEl, next);

        return {
          dockHWith: +dockHWith.toFixed(2),
          dockHWithout: +dockHWithout.toFixed(2),
          statusH: +statusRect.height.toFixed(2),
          statusLeft: +statusRect.left.toFixed(2),
          statusRightGap: +(window.innerWidth - statusRect.right).toFixed(2),
          statusTop: +statusRect.top.toFixed(2),
          lineBottomGap: +(window.innerHeight - lineRect.bottom).toFixed(2),
          composerBottom: +composerRect.bottom.toFixed(2),
          lineVisibility,
        };
      });

      expect(m.dockHWith, `dock height unchanged at inset ${inset}`).toBe(m.dockHWithout);

      if (inset === "34px") {
        expect(m.statusH).toBe(16);
        expect(m.lineVisibility).toBe("visible");
        expect(m.lineBottomGap).toBeGreaterThanOrEqual(19);
        expect(m.statusLeft).toBeGreaterThanOrEqual(24);
        expect(m.statusRightGap).toBeGreaterThanOrEqual(24);
        expect(m.statusTop).toBeGreaterThanOrEqual(m.composerBottom);
        const aria = await status.ariaSnapshot();
        expect(aria).toContain("account work");
        expect(aria).toContain("5h: 62% left");
      } else {
        expect(m.statusH, `height 0 at inset ${inset}`).toBe(0);
        expect(m.lineVisibility, `visibility hidden at inset ${inset}`).toBe("hidden");
        const aria = await status.ariaSnapshot();
        expect(aria.trim(), `hidden from a11y tree at inset ${inset}`).toBe("");
      }
    }
  });

  test("375, 390, and 430px with long account, 3 windows (weekly (model a)), and multi-day reset on tightest", async ({
    page,
  }) => {
    await openComposerFixture(page, "safe-status-long");
    await setSafeBottom(page, "34px");

    for (const width of [375, 390, 430]) {
      await page.setViewportSize({ width, height: 844 });
      await page.evaluate(
        () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
      );

      const m = await page.evaluate(() => {
        const statusEl = document.querySelector<HTMLElement>("[data-composer-safe-status]")!;
        const lineEl = statusEl.querySelector<HTMLElement>("[data-safe-status-line]")!;
        const clipRect = lineEl.getBoundingClientRect();
        const acctEl = statusEl.querySelector<HTMLElement>("[data-safe-status-account]")!;
        const acctRect = acctEl.getBoundingClientRect();
        const acctStyle = getComputedStyle(acctEl);
        const segEls = [...statusEl.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
        const segMetrics = segEls.map((el) => {
          const r = el.getBoundingClientRect();
          const inFirstRow =
            r.top >= clipRect.top - 0.5 &&
            r.bottom <= clipRect.bottom + 0.5;
          const completelyBelowClip = r.top >= clipRect.bottom - 0.5;
          const horizontallyInside =
            r.left >= clipRect.left - 0.5 &&
            r.right <= clipRect.right + 0.5 &&
            el.scrollWidth <= el.clientWidth + 1;
          return {
            text: el.textContent ?? "",
            tightest: el.hasAttribute("data-safe-status-tightest"),
            isReset: el.hasAttribute("data-safe-status-reset"),
            signal: el.getAttribute("data-signal"),
            inFirstRow,
            completelyBelowClip,
            horizontallyInside,
          };
        });
        return {
          clipLeft: +clipRect.left.toFixed(2),
          clipRightGap: +(window.innerWidth - clipRect.right).toFixed(2),
          lineScrollOverflowX: lineEl.scrollWidth > lineEl.clientWidth + 1,
          acctInFirstRow:
            acctRect.top >= clipRect.top - 0.5 &&
            acctRect.bottom <= clipRect.bottom + 0.5 &&
            acctRect.left >= clipRect.left - 0.5 &&
            acctRect.right <= clipRect.right + 0.5,
          acctTruncated: acctEl.scrollWidth > acctEl.clientWidth,
          acctEllipsis: acctStyle.textOverflow === "ellipsis",
          segMetrics,
        };
      });

      expect(m.clipLeft, `left margin >= 24 at ${width}px`).toBeGreaterThanOrEqual(24);
      expect(m.clipRightGap, `right margin >= 24 at ${width}px`).toBeGreaterThanOrEqual(24);
      expect(m.lineScrollOverflowX, `no horizontal overflow at ${width}px`).toBe(false);
      expect(m.acctInFirstRow, `account sits fully in row 1 at ${width}px`).toBe(true);
      expect(m.acctEllipsis, `account uses ellipsis at ${width}px`).toBe(true);
      expect(m.acctTruncated, `long account truncates at ${width}px`).toBe(true);

      // Tightest percentage must ALWAYS be visible in row 1 (never wrapped away).
      const tightest = m.segMetrics.find((s) => s.tightest);
      expect(tightest, `tightest item exists at ${width}px`).toBeTruthy();
      expect(tightest?.text, `tightest is 7d 8% at ${width}px`).toBe(" · 7d 8%");
      expect(tightest?.signal, `tightest has failed signal at ${width}px`).toBe("failed");
      expect(tightest?.inFirstRow, `tightest percentage visible in row 1 at ${width}px`).toBe(true);
      expect(tightest?.horizontallyInside, `tightest not horizontally clipped at ${width}px`).toBe(true);

      // Every item is either completely inside row 1 (never half-clipped) OR completely outside below the clip box.
      for (const seg of m.segMetrics) {
        if (seg.inFirstRow) {
          expect(seg.horizontallyInside, `row-1 item "${seg.text}" not half-clipped at ${width}px`).toBe(true);
        } else {
          expect(seg.completelyBelowClip, `wrapped item "${seg.text}" completely outside clip box at ${width}px`).toBe(true);
        }
      }
      // At least one trailing item wraps cleanly out of view on 375px given the long account + 3 windows + multi-day reset.
      if (width === 375) {
        expect(m.segMetrics.some((s) => !s.inFirstRow), "trailing overflow wraps to row 2 on 375px").toBe(true);
      }
    }
  });

  test("stale healthy data shows ~ in neutral faint with no signal and no reset item", async ({ page }) => {
    await openComposerFixture(page, "safe-status-stale");
    await setSafeBottom(page, "34px");

    const info = await page.evaluate(() => {
      const line = document.querySelector<HTMLElement>("[data-safe-status-line]")!;
      const lineColor = getComputedStyle(line).color;
      const segs = [...line.querySelectorAll<HTMLElement>("[data-safe-status-segment]")].map((el) => ({
        text: el.textContent ?? "",
        signal: el.getAttribute("data-signal"),
        isReset: el.hasAttribute("data-safe-status-reset"),
        color: getComputedStyle(el).color,
      }));
      return { lineColor, segs };
    });

    expect(info.segs.length).toBe(2);
    expect(info.segs[0]?.text).toBe(" · 5h 62%~");
    expect(info.segs[1]?.text).toBe(" · 7d 81%~");
    for (const seg of info.segs) {
      expect(seg.signal).toBeNull();
      expect(seg.isReset).toBe(false);
      expect(seg.color).toBe(info.lineColor);
    }
  });

  test("small (87.5%) and xlarge (125%) font sizes scale to 1rem without clipping or touching composer / home indicator", async ({
    page,
  }) => {
    await openComposerFixture(page, "safe-status-long");

    for (const [label, pct, expectedHeight] of [
      ["small", "87.5%", 14],
      ["xlarge", "125%", 20],
    ] as const) {
      await page.evaluate((fontSize) => {
        document.documentElement.style.fontSize = fontSize;
      }, pct);

      // Hidden at inset 0px even at xlarge / small font sizes
      await setSafeBottom(page, "0px");
      const hiddenMetrics = await page.evaluate(() => {
        const statusEl = document.querySelector<HTMLElement>("[data-composer-safe-status]")!;
        const lineEl = statusEl.querySelector<HTMLElement>("[data-safe-status-line]")!;
        return {
          statusH: +statusEl.getBoundingClientRect().height.toFixed(2),
          visibility: getComputedStyle(lineEl).visibility,
        };
      });
      expect(hiddenMetrics.statusH, `${label} hidden height at inset 0`).toBe(0);
      expect(hiddenMetrics.visibility, `${label} visibility hidden at inset 0`).toBe("hidden");

      // Visible at inset 34px: scales to exact 1rem without clipping or touching composer / home indicator (13px from bottom)
      await setSafeBottom(page, "34px");
      const m = await page.evaluate(() => {
        const statusEl = document.querySelector<HTMLElement>("[data-composer-safe-status]")!;
        const lineEl = statusEl.querySelector<HTMLElement>("[data-safe-status-line]")!;
        const acctEl = lineEl.querySelector<HTMLElement>("[data-safe-status-account]")!;
        const tightestEl = lineEl.querySelector<HTMLElement>("[data-safe-status-tightest]")!;
        const composerEl = document.querySelector<HTMLElement>("[data-composer]")!;
        const sr = statusEl.getBoundingClientRect();
        const lr = lineEl.getBoundingClientRect();
        const ar = acctEl.getBoundingClientRect();
        const tr = tightestEl.getBoundingClientRect();
        const cr = composerEl.getBoundingClientRect();
        return {
          statusH: +sr.height.toFixed(2),
          lineH: +lr.height.toFixed(2),
          lineHeightCss: parseFloat(getComputedStyle(lineEl).lineHeight),
          visibility: getComputedStyle(lineEl).visibility,
          bottomGap: +(window.innerHeight - sr.bottom).toFixed(2),
          composerToStatusGap: +(sr.top - cr.bottom).toFixed(2),
          acctVerticalClipped: ar.height > sr.height + 0.5 || acctEl.scrollHeight > acctEl.clientHeight + 1,
          tightestInRow1: tr.top >= sr.top - 0.5 && tr.bottom <= sr.bottom + 0.5,
        };
      });

      expect(m.visibility, `${label} visible at inset 34px`).toBe("visible");
      expect(m.statusH, `${label} status height equals 1rem (${expectedHeight}px)`).toBe(expectedHeight);
      expect(m.lineH, `${label} line height equals 1rem (${expectedHeight}px)`).toBe(expectedHeight);
      expect(m.lineHeightCss, `${label} computed line-height fits inside container`).toBeLessThanOrEqual(m.statusH + 0.5);
      expect(m.acctVerticalClipped, `${label} text is not vertically clipped`).toBe(false);
      expect(m.tightestInRow1, `${label} tightest percentage sits cleanly in row 1`).toBe(true);
      expect(m.bottomGap, `${label} clears home indicator (>= 19px from bottom)`).toBeGreaterThanOrEqual(19);
      expect(m.composerToStatusGap, `${label} does not touch composer`).toBeGreaterThanOrEqual(4);
    }
  });

  test("does not mount on read-only, new-session, or chat-home views", async ({ page }) => {
    await openPreviewScenario(page, "error-offline");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    await openComposerFixture(page, "disabled");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    await openPreviewScenario(page, "session-new");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    await openPreviewScenario(page, "instant-chat");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);
  });
}

test.describe("phone bottom safe-area status (webkit)", () => {
  test.skip(({ browserName }) => browserName !== "webkit", "runs in mobile-webkit project");
  registerMobileSafeStatusTests();
});

test.describe("phone bottom safe-area status (chromium)", () => {
  test.use({ ...iphoneChromiumEmulation, viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  test.skip(({ browserName }) => browserName !== "chromium", "runs in desktop-chromium project with mobile emulation");
  registerMobileSafeStatusTests();
});

test.describe("desktop viewport never mounts safe-area status", () => {
  test.skip(({ hasTouch }) => hasTouch, "runs in desktop viewport only");

  test("absent on desktop even when --safe-bottom is 34px", async ({ page }) => {
    await openComposerFixture(page, "safe-status");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);
  });
});
