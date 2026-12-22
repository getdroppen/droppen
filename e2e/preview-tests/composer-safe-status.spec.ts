import { devices, expect, test, type Page } from "@playwright/test";

// Phone bottom safe-area account + quota status line (`.safe-status`):
// - opens to 16px ONLY when `--safe-bottom` is in 30–40px (e.g. 34px portrait
//   home-indicator inset); collapses to 0px and `visibility: hidden` for 0, 21,
//   and 60px (and is removed from the accessibility tree);
// - positioned inside `.pb-safe` at bottom >= 19px and inline margins >= 24px,
//   never overlapping `[data-composer]`;
// - adds 0px to the `.pb-safe` composer container height across all 4 insets
//   (compared to removing the element);
// - across 375, 390, and 430px viewports with a very long account name and 3
//   quota windows (tightest last): zero horizontal overflow, account truncates
//   with ellipsis, no quota item is half-clipped, and the tightest item always
//   survives;
// - never mounts on desktop, new-session, chat-home, or read-only sessions;
// - non-interactive (`pointer-events: none`, zero buttons/links/title/live).

const { defaultBrowserType: _ignoredBrowserType, ...iphoneChromiumEmulation } = devices["iPhone 13"];

async function setSafeBottom(page: Page, value: string): Promise<void> {
  await page.evaluate((v) => {
    document.documentElement.style.setProperty("--safe-bottom", v);
  }, value);
  // Wait two frames for layout + ResizeObserver + container query to settle.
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
          winW: window.innerWidth,
          winH: window.innerHeight,
          dockHWith: +dockHWith.toFixed(2),
          dockHWithout: +dockHWithout.toFixed(2),
          statusH: +statusRect.height.toFixed(2),
          statusLeft: +statusRect.left.toFixed(2),
          statusRightGap: +(window.innerWidth - statusRect.right).toFixed(2),
          statusBottomGap: +(window.innerHeight - statusRect.bottom).toFixed(2),
          statusTop: +statusRect.top.toFixed(2),
          lineBottomGap: +(window.innerHeight - lineRect.bottom).toFixed(2),
          composerBottom: +composerRect.bottom.toFixed(2),
          lineVisibility,
        };
      });

      // Exact same composer dock height as main across all 4 insets.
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

  test("375, 390, and 430px with long account name: no overflow, whole quota items only, tightest kept", async ({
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
        const statusRect = statusEl.getBoundingClientRect();
        const acctEl = statusEl.querySelector<HTMLElement>("[data-safe-status-account]")!;
        const acctStyle = getComputedStyle(acctEl);
        const segEls = [...statusEl.querySelectorAll<HTMLElement>("[data-safe-status-segment]")];
        const segMetrics = segEls.map((el) => {
          const r = el.getBoundingClientRect();
          return {
            text: el.textContent ?? "",
            tightest: el.hasAttribute("data-safe-status-tightest"),
            signal: el.getAttribute("data-signal"),
            overflowSelf: el.scrollWidth > el.clientWidth + 1,
            clippedLeft: r.left < statusRect.left - 0.5,
            clippedRight: r.right > statusRect.right + 0.5,
          };
        });
        return {
          statusScrollOverflow: statusEl.scrollWidth > statusEl.clientWidth + 1,
          statusLeft: +statusRect.left.toFixed(2),
          statusRightGap: +(window.innerWidth - statusRect.right).toFixed(2),
          acctTruncated: acctEl.scrollWidth > acctEl.clientWidth,
          acctEllipsis: acctStyle.textOverflow === "ellipsis",
          segMetrics,
        };
      });

      expect(m.statusScrollOverflow, `no overflow at ${width}px`).toBe(false);
      expect(m.statusLeft, `left margin >= 24 at ${width}px`).toBeGreaterThanOrEqual(24);
      expect(m.statusRightGap, `right margin >= 24 at ${width}px`).toBeGreaterThanOrEqual(24);
      expect(m.acctEllipsis, `account uses ellipsis at ${width}px`).toBe(true);
      expect(m.acctTruncated, `long account truncates at ${width}px`).toBe(true);
      expect(m.segMetrics.length, `at least tightest segment visible at ${width}px`).toBeGreaterThanOrEqual(1);
      expect(m.segMetrics.length, `at most 3 segments at ${width}px`).toBeLessThanOrEqual(3);
      expect(
        m.segMetrics.some((s) => s.tightest && s.text.startsWith("5h 8%") && s.signal === "failed"),
        `tightest segment always kept at ${width}px`,
      ).toBe(true);
      for (const seg of m.segMetrics) {
        expect(seg.overflowSelf, `segment "${seg.text}" not self-overflowing at ${width}px`).toBe(false);
        expect(seg.clippedLeft, `segment "${seg.text}" not left-clipped at ${width}px`).toBe(false);
        expect(seg.clippedRight, `segment "${seg.text}" not right-clipped at ${width}px`).toBe(false);
      }
    }
  });

  test("does not mount on read-only, new-session, or chat-home views", async ({ page }) => {
    // 1. Read-only offline copy
    await openPreviewScenario(page, "error-offline");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    // 2. Disabled / read-only composer fixture
    await openComposerFixture(page, "disabled");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    // 3. New session view
    await openPreviewScenario(page, "session-new");
    await setSafeBottom(page, "34px");
    await expect(page.locator("[data-composer-safe-status]")).toHaveCount(0);

    // 4. Instant chat home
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
