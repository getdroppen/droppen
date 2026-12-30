import { expect, test, type Page } from "@playwright/test";

const VIEWPORT_WIDTHS = [2560, 1920, 1440, 1280, 1024, 860, 768, 390, 320] as const;

const SETTINGS_CATEGORIES = [
  { id: "general", scenario: "settings-general", route: "/settings?section=general", wait: '[aria-label="font size"]' },
  { id: "accounts", scenario: "accounts-quota-layout", route: "/settings?section=accounts", wait: "[data-account-list]" },
  { id: "mcp", scenario: "settings-mcp", route: "/settings?section=mcp", wait: "[data-mcp-section]" },
  { id: "voice", scenario: "settings-voice", route: "/settings?section=voice", wait: "[data-voice-section]" },
  { id: "access", scenario: "settings-access", route: "/settings?section=access", wait: '[data-testid="droppen-section"]' },
  { id: "scheduled tasks", scenario: "settings-schedules", route: "/settings?section=scheduled%20tasks", wait: "[data-schedules-list]" },
] as const;

const LOCALES = [
  { lang: "en", locale: "en-US" },
  { lang: "zh-CN", locale: "zh-CN" },
  { lang: "zh-TW", locale: "zh-TW" },
  { lang: "ja", locale: "ja-JP" },
] as const;

const EXPECTED_LONG_MANAGED_DIR = "/Users/alex/.local/share/remote-hand/instances/droppen-app/claude/projects";
const UNBROKEN_72_CHAR_TOKEN = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdefdeadbeef";

interface ColumnMeasurement {
  availWidth: number;
  colWidth: number;
  colLeft: number;
  colRight: number;
  docOverflow: number;
  pageOverflow: number;
}

async function measureColumn(page: Page): Promise<ColumnMeasurement> {
  return page.evaluate(() => {
    const pageEl = document.querySelector("[data-settings-page]") as HTMLElement | null;
    const colEl = document.querySelector("[data-settings-column]") as HTMLElement | null;
    if (!pageEl || !colEl) throw new Error("Missing [data-settings-page] or [data-settings-column]");
    const ps = getComputedStyle(pageEl);
    const availWidth = pageEl.clientWidth - parseFloat(ps.paddingLeft) - parseFloat(ps.paddingRight);
    const rect = colEl.getBoundingClientRect();
    return {
      availWidth: +availWidth.toFixed(1),
      colWidth: +rect.width.toFixed(1),
      colLeft: +rect.left.toFixed(1),
      colRight: +rect.right.toFixed(1),
      docOverflow: document.documentElement.scrollWidth - window.innerWidth,
      pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
    };
  });
}

async function inspectManagedPath(page: Page) {
  return page.evaluate(() => {
    const lineEl = document.querySelector("[data-managed-dir-line]") as HTMLElement | null;
    const labelEl = document.querySelector("[data-managed-dir-label]") as HTMLElement | null;
    const pathEl = document.querySelector("[data-managed-dir-path]") as HTMLElement | null;
    if (!lineEl || !labelEl || !pathEl) throw new Error("Missing managed config dir line elements");
    const fullText = pathEl.textContent ?? "";
    const lineText = (lineEl.textContent ?? "").trim();

    // Measure label's last visual line top.
    const labelRange = document.createRange();
    labelRange.selectNodeContents(labelEl);
    const labelRects = [...labelRange.getClientRects()];
    const labelBottom = labelRects.length ? Math.round(labelRects[labelRects.length - 1]!.bottom) : 0;
    const labelTop = labelRects.length ? Math.round(labelRects[labelRects.length - 1]!.top) : 0;

    // Walk every character in the path to group exact visual lines.
    const walker = document.createTreeWalker(pathEl, NodeFilter.SHOW_TEXT);
    const lines: Array<{ top: number; bottom: number; text: string }> = [];
    let node: Text | null;
    while ((node = walker.nextNode() as Text | null)) {
      const value = node.nodeValue ?? "";
      for (let i = 0; i < value.length; i++) {
        const range = document.createRange();
        range.setStart(node, i);
        range.setEnd(node, i + 1);
        const rect = range.getBoundingClientRect();
        const top = Math.round(rect.top);
        const bottom = Math.round(rect.bottom);
        const prev = lines[lines.length - 1];
        if (!prev || Math.abs(prev.top - top) > 3) {
          lines.push({ top, bottom, text: value[i]! });
        } else {
          prev.text += value[i]!;
          if (bottom > prev.bottom) prev.bottom = bottom;
        }
      }
    }

    // Select the path and verify Selection.toString() matches character-for-character.
    const sel = window.getSelection()!;
    const selRange = document.createRange();
    selRange.selectNodeContents(pathEl);
    sel.removeAllRanges();
    sel.addRange(selRange);
    const selected = sel.toString();
    sel.removeAllRanges();

    return {
      lineText,
      fullText,
      selected,
      labelTop,
      labelBottom,
      firstPathLineTop: lines[0]?.top ?? 0,
      lines: lines.map((l) => l.text),
      lineWidth: Math.round(lineEl.getBoundingClientRect().width),
      overflow: document.documentElement.scrollWidth - window.innerWidth,
    };
  });
}

async function windowFindText(page: Page, query: string): Promise<boolean> {
  return page.evaluate((needle) => {
    window.getSelection()?.removeAllRanges();
    const fn = (window as unknown as { find?: (q: string) => boolean }).find;
    if (typeof fn !== "function") return false;
    const found = fn.call(window, needle);
    window.getSelection()?.removeAllRanges();
    return found;
  }, query);
}

test.describe("Settings 60rem content column and path wrapping", () => {
  test("all settings categories share a 60rem (960px) column with consistent edges and zero overflow across widths", async ({
    browser,
    baseURL,
    isMobile,
  }) => {
    test.skip(isMobile, "exercises full desktop-to-mobile width matrix in one context");
    const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, locale: "en-US" });
    const page = await context.newPage();

    try {
      const byWidth = new Map<number, Array<{ id: string } & ColumnMeasurement>>();

      for (const cat of SETTINGS_CATEGORIES) {
        await page.setViewportSize({ width: 1920, height: 1080 });
        await page.goto(`${baseURL}${cat.route}&scenario=${cat.scenario}&theme=light&lang=en&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator(cat.wait)).toBeVisible();

        for (const width of VIEWPORT_WIDTHS) {
          await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
          await page.waitForTimeout(60);
          const m = await measureColumn(page);
          const expectedWidth = Math.min(m.availWidth, 960);
          expect(
            Math.abs(m.colWidth - expectedWidth),
            `${cat.id} at ${width}px: expected colWidth=${expectedWidth}, got ${m.colWidth} (avail=${m.availWidth})`,
          ).toBeLessThanOrEqual(1.5);
          expect(m.docOverflow, `${cat.id} at ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(m.pageOverflow, `${cat.id} at ${width}px pageOverflow`).toBeLessThanOrEqual(1);

          // At <=1024px with the settings sidebar (or mobile), available width is below 768px,
          // so the layout geometry matches the previous 48rem column verbatim.
          if (width <= 1024) {
            expect(m.availWidth, `${cat.id} at ${width}px should fill available width (< 768)`).toBeLessThan(768);
            expect(Math.abs(m.colWidth - m.availWidth), `${cat.id} at ${width}px fills available width`).toBeLessThanOrEqual(1.5);
          }

          const bucket = byWidth.get(width) ?? [];
          bucket.push({ id: cat.id, ...m });
          byWidth.set(width, bucket);
        }
      }

      // Every category at the same viewport width shares identical left and right column edges.
      for (const [width, entries] of byWidth.entries()) {
        const lefts = entries.map((e) => e.colLeft);
        const rights = entries.map((e) => e.colRight);
        expect(Math.max(...lefts) - Math.min(...lefts), `left edge spread at ${width}px`).toBeLessThanOrEqual(1.5);
        expect(Math.max(...rights) - Math.min(...rights), `right edge spread at ${width}px`).toBeLessThanOrEqual(1.5);
      }

      // Visible explanatory prose stays capped at 40rem (640px) inside the 60rem (960px) column.
      await page.setViewportSize({ width: 1920, height: 1080 });
      for (const check of [
        { name: "accounts-managed-note", url: `${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=en&chrome=0`, selector: "[data-managed-dir-note] p:first-child" },
        { name: "acp-lead-hint", url: `${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=en&chrome=0`, selector: '[data-provider-panel="acp"] p' },
        { name: "mcp-lead-hint", url: `${baseURL}/settings?section=mcp&scenario=settings-mcp&theme=light&lang=en&chrome=0`, selector: "[data-mcp-section] p" },
        { name: "voice-lead-hint", url: `${baseURL}/settings?section=voice&scenario=settings-voice&theme=light&lang=en&chrome=0`, selector: "[data-voice-section] p" },
        { name: "access-remote-hint", url: `${baseURL}/settings?section=access&scenario=settings-access&theme=light&lang=en&chrome=0`, selector: '[data-testid="droppen-remote-access"] p' },
        { name: "schedules-clock-hint", url: `${baseURL}/settings?section=scheduled%20tasks&scenario=settings-schedules&theme=light&lang=en&chrome=0`, selector: "[data-schedule-clock]" },
      ]) {
        await page.goto(check.url, { waitUntil: "networkidle" });
        await page.evaluate(() => document.fonts.ready);
        const loc = page.locator(check.selector).first();
        await expect(loc).toBeVisible();
        const box = await loc.boundingBox();
        expect(box?.width ?? 0, `${check.name} prose width <= 40rem (640px)`).toBeLessThanOrEqual(641);
      }

      // Updates page and schedule editor share the same 60rem cap with zero overflow.
      for (const extra of [
        { name: "updates", url: `${baseURL}/updates?scenario=desktop-updates&theme=light&lang=en&chrome=0`, wait: '[data-testid="updates-state"]' },
        { name: "schedule-editor", url: `${baseURL}/settings?section=scheduled%20tasks&schedule=new&scenario=settings-schedules&theme=light&lang=en&chrome=0`, wait: "[data-schedule-editor]" },
      ]) {
        await page.setViewportSize({ width: 1920, height: 1080 });
        await page.goto(extra.url, { waitUntil: "networkidle" });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator(extra.wait)).toBeVisible();
        for (const width of VIEWPORT_WIDTHS) {
          await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
          await page.waitForTimeout(60);
          const m = await measureColumn(page);
          const expectedWidth = Math.min(m.availWidth, 960);
          expect(
            Math.abs(m.colWidth - expectedWidth),
            `${extra.name} at ${width}px: expected ${expectedWidth}, got ${m.colWidth}`,
          ).toBeLessThanOrEqual(1.5);
          expect(m.docOverflow, `${extra.name} at ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(m.pageOverflow, `${extra.name} at ${width}px pageOverflow`).toBeLessThanOrEqual(1);
        }
      }
    } finally {
      await context.close();
    }
  });

  // Runs on BOTH desktop-chromium and mobile-webkit to cover Chrome and Safari/iOS WebKit.
  test("managed config dir stays on its own line, moves intact before breaking after slashes, matches browser Find, and copies verbatim across 4 locales", async ({
    browser,
    browserName,
    baseURL,
  }) => {
    for (const { lang, locale } of LOCALES) {
      const desktopContext = await browser.newContext({ viewport: { width: 1920, height: 1000 }, locale });
      try {
        const page = await desktopContext.newPage();
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("[data-managed-dir-path]")).toBeVisible();

        // 1920px: separate line without leading middle dot, path fits intact on one line.
        const wide = await inspectManagedPath(page);
        expect(wide.fullText).toBe(EXPECTED_LONG_MANAGED_DIR);
        expect(wide.lineText.startsWith("·"), `${lang} managed dir line must not start with middle dot`).toBe(false);
        expect(wide.lines.length, `${lang} @ 1920px long path fits on one line`).toBe(1);
        expect(wide.selected, `${lang} @ 1920px selection copy matches verbatim`).toBe(EXPECTED_LONG_MANAGED_DIR);
        expect(wide.overflow, `${lang} @ 1920px no horizontal overflow`).toBeLessThanOrEqual(1);
        if (browserName === "chromium") {
          expect(await windowFindText(page, EXPECTED_LONG_MANAGED_DIR), `${lang} @ 1920px Chromium window.find(full path)`).toBe(true);
          expect(await windowFindText(page, "share/remote-hand"), `${lang} @ 1920px Chromium window.find(cross-segment)`).toBe(true);
        }

        // Constrain the managed dir line to 540px so `label + path` overflows one line while
        // the path itself (~488px) fits on one line: the whole path must wrap onto the next line intact.
        await page.evaluate(() => {
          const lineEl = document.querySelector("[data-managed-dir-line]") as HTMLElement;
          lineEl.style.maxWidth = "540px";
        });
        const wholeWrap = await inspectManagedPath(page);
        expect(
          wholeWrap.firstPathLineTop,
          `${lang} @ 540px whole path moves below label before splitting`,
        ).toBeGreaterThan(wholeWrap.labelTop + 4);
        expect(wholeWrap.lines.length, `${lang} @ 540px whole path stays unbroken on its own line`).toBe(1);
        expect(wholeWrap.selected, `${lang} @ 540px selection copy matches verbatim`).toBe(EXPECTED_LONG_MANAGED_DIR);
      } finally {
        await desktopContext.close();
      }

      // 390px phone context: whole path moves below label AND wraps onto 2+ lines strictly after `/`.
      const mobileContext = await browser.newContext({ viewport: { width: 390, height: 844 }, locale });
      try {
        const page = await mobileContext.newPage();
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("[data-managed-dir-path]")).toBeVisible();

        const mobile = await inspectManagedPath(page);
        expect(mobile.fullText).toBe(EXPECTED_LONG_MANAGED_DIR);
        expect(
          mobile.firstPathLineTop,
          `${lang} @ 390px path starts on its own line below label`,
        ).toBeGreaterThan(mobile.labelTop + 4);
        expect(mobile.lines.length, `${lang} @ 390px long path wraps across multiple lines`).toBeGreaterThanOrEqual(2);
        expect(mobile.lines.join(""), `${lang} @ 390px lines reconstruct full path`).toBe(EXPECTED_LONG_MANAGED_DIR);
        expect(mobile.selected, `${lang} @ 390px selection copy matches verbatim`).toBe(EXPECTED_LONG_MANAGED_DIR);
        expect(mobile.overflow, `${lang} @ 390px no horizontal overflow`).toBeLessThanOrEqual(1);
        for (let i = 0; i < mobile.lines.length - 1; i++) {
          expect(
            mobile.lines[i]!.endsWith("/"),
            `${lang} @ 390px line ${i} must break only after '/': ${JSON.stringify(mobile.lines)}`,
          ).toBe(true);
        }
        if (browserName === "chromium") {
          expect(await windowFindText(page, EXPECTED_LONG_MANAGED_DIR), `${lang} @ 390px Chromium window.find(full path)`).toBe(true);
          expect(await windowFindText(page, "share/remote-hand"), `${lang} @ 390px Chromium window.find(cross-segment)`).toBe(true);
        }
      } finally {
        await mobileContext.close();
      }
    }
  });

  // Runs on BOTH desktop-chromium and mobile-webkit: verifies a real rendered path with an
  // exact-limit 16-char segment (fits at 320px across all 4 locales) and oversized segments
  // (wrap cleanly without overflow while keeping browser Find and verbatim copy working).
  test("BreakablePath keeps 16-char segments intact at 320px across 4 locales and wraps longer segments cleanly without overflow", async ({
    browser,
    browserName,
    baseURL,
  }) => {
    const exact16Segment = "alpha-beta-1234/";
    const exact16Path = `/Users/alex/${exact16Segment}projects`;

    // 1) Exact-limit 16-char hyphenated segment at 320px across all 4 locales, both inline and in table.
    for (const { lang, locale } of LOCALES) {
      const ctx = await browser.newContext({ viewport: { width: 320, height: 844 }, locale });
      await ctx.addInitScript((paths) => {
        (window as unknown as { __previewSettingsPaths?: Record<string, string> }).__previewSettingsPaths = paths;
      }, { claudeManagedDir: exact16Path, claudeDir: exact16Path });
      try {
        const page = await ctx.newPage();

        // Inline (Accounts managed config dir)
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("[data-managed-dir-path]")).toBeVisible();
        const inlineRes = await inspectManagedPath(page);
        expect(inlineRes.fullText).toBe(exact16Path);
        expect(inlineRes.overflow, `exact-16 inline ${lang} @ 320px overflow`).toBeLessThanOrEqual(1);
        expect(
          inlineRes.lines.some((line) => line.includes(exact16Segment)),
          `exact-16 inline ${lang} @ 320px keeps ${exact16Segment} unbroken: ${JSON.stringify(inlineRes.lines)}`,
        ).toBe(true);

        // Table (General -> Server Info)
        await page.goto(`${baseURL}/settings?section=general&scenario=settings-general&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("table [data-breakable-path]").first()).toBeVisible();
        const tableRes = await page.evaluate(() => {
          const pageEl = document.querySelector("[data-settings-page]") as HTMLElement;
          const table = document.querySelector("table") as HTMLElement;
          return {
            docOverflow: document.documentElement.scrollWidth - window.innerWidth,
            pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
            tableOverflow: table.scrollWidth - table.clientWidth,
          };
        });
        expect(tableRes.docOverflow, `exact-16 table ${lang} @ 320px docOverflow`).toBeLessThanOrEqual(1);
        expect(tableRes.pageOverflow, `exact-16 table ${lang} @ 320px pageOverflow`).toBeLessThanOrEqual(1);
        expect(tableRes.tableOverflow, `exact-16 table ${lang} @ 320px tableOverflow`).toBeLessThanOrEqual(1);
      } finally {
        await ctx.close();
      }
    }

    // 2) Oversized segments (long hyphenated dir & 72-char unbroken token) rendered via real props.
    const oversizedPaths = [
      "/Users/alex/share/a-very-long-directory-name-that-exceeds-a-narrow-mobile-viewport/projects",
      `/Users/alex/share/${UNBROKEN_72_CHAR_TOKEN}/projects`,
    ];

    for (const longPath of oversizedPaths) {
      const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "en-US" });
      await ctx.addInitScript((paths) => {
        (window as unknown as { __previewSettingsPaths?: Record<string, string> }).__previewSettingsPaths = paths;
      }, { claudeManagedDir: longPath, claudeDir: longPath });
      try {
        const page = await ctx.newPage();

        // Inline (Accounts managed config dir)
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=en&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("[data-managed-dir-path]")).toBeVisible();

        for (const width of [390, 320] as const) {
          await page.setViewportSize({ width, height: 844 });
          await page.waitForTimeout(60);
          const measured = await inspectManagedPath(page);
          expect(measured.fullText).toBe(longPath);
          expect(measured.selected, `accounts oversized @ ${width}px verbatim copy`).toBe(longPath);
          expect(measured.overflow, `accounts oversized @ ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(measured.lines.length, `accounts oversized @ ${width}px wraps cleanly`).toBeGreaterThanOrEqual(2);
          if (browserName === "chromium") {
            expect(await windowFindText(page, longPath), `accounts oversized @ ${width}px window.find(full)`).toBe(true);
            expect(await windowFindText(page, "alex/share"), `accounts oversized @ ${width}px window.find(cross)`).toBe(true);
          }
        }

        // Table (General -> Server Info)
        await page.setViewportSize({ width: 390, height: 844 });
        await page.goto(`${baseURL}/settings?section=general&scenario=settings-general&theme=light&lang=en&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("table [data-breakable-path]").first()).toBeVisible();

        if (browserName === "chromium") {
          expect(await windowFindText(page, longPath), "general table oversized Chromium window.find(full)").toBe(true);
          expect(await windowFindText(page, "alex/share"), "general table oversized Chromium window.find(cross)").toBe(true);
        }

        for (const width of [390, 320] as const) {
          await page.setViewportSize({ width, height: 844 });
          await page.waitForTimeout(60);
          const measured = await page.evaluate(() => {
            const pageEl = document.querySelector("[data-settings-page]") as HTMLElement;
            const table = document.querySelector("table") as HTMLElement;
            return {
              docOverflow: document.documentElement.scrollWidth - window.innerWidth,
              pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
              tableOverflow: table.scrollWidth - table.clientWidth,
            };
          });
          expect(measured.docOverflow, `general table oversized @ ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(measured.pageOverflow, `general table oversized @ ${width}px pageOverflow`).toBeLessThanOrEqual(1);
          expect(measured.tableOverflow, `general table oversized @ ${width}px tableOverflow`).toBeLessThanOrEqual(1);
        }
      } finally {
        await ctx.close();
      }
    }
  });

  // Runs on BOTH desktop-chromium and mobile-webkit across all 3 pages using SettingsTableRow.
  test("SettingsTableRow wraps 64+ char unbroken tokens without horizontal overflow at 390 and 320", async ({
    browser,
    baseURL,
  }) => {
    const pages = [
      { name: "general-server-info", url: `${baseURL}/settings?section=general&scenario=settings-general&theme=light&lang=en&chrome=0`, wait: "table tbody tr" },
      { name: "access-droppen-link", url: `${baseURL}/settings?section=access&scenario=settings-access&theme=light&lang=en&chrome=0`, wait: '[data-testid="droppen-linked"] tr' },
      { name: "updates-release-facts", url: `${baseURL}/updates?scenario=desktop-updates&theme=light&lang=en&chrome=0`, wait: '[data-testid="updates-facts"] table tr' },
    ] as const;

    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "en-US" });
    const page = await context.newPage();

    try {
      for (const target of pages) {
        await page.setViewportSize({ width: 390, height: 844 });
        await page.goto(target.url, { waitUntil: "networkidle" });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator(target.wait).first()).toBeVisible();

        // Replace the first SettingsTableRow value cell with a 72-char unbroken token (no spaces, slashes, or hyphens).
        await page.evaluate((token) => {
          const td = document.querySelector("table tbody tr td:nth-child(2)") as HTMLElement | null;
          if (!td) throw new Error("Missing SettingsTableRow value cell");
          td.textContent = token;
        }, UNBROKEN_72_CHAR_TOKEN);

        for (const width of [390, 320] as const) {
          await page.setViewportSize({ width, height: 844 });
          await page.waitForTimeout(60);

          const measured = await page.evaluate(() => {
            const pageEl = document.querySelector("[data-settings-page]") as HTMLElement | null;
            const table = document.querySelector("table") as HTMLElement | null;
            const td = document.querySelector("table tbody tr td:nth-child(2)") as HTMLElement | null;
            if (!pageEl || !table || !td) throw new Error("Missing settings table elements");
            const range = document.createRange();
            range.selectNodeContents(td);
            const rects = [...range.getClientRects()];
            return {
              docOverflow: document.documentElement.scrollWidth - window.innerWidth,
              pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
              tableOverflow: table.scrollWidth - table.clientWidth,
              tdRight: Math.round(td.getBoundingClientRect().right),
              winW: window.innerWidth,
              wrappedLines: rects.length,
            };
          });

          expect(measured.docOverflow, `${target.name} @ ${width}px docOverflow`).toBeLessThanOrEqual(1);
          expect(measured.pageOverflow, `${target.name} @ ${width}px pageOverflow`).toBeLessThanOrEqual(1);
          expect(measured.tableOverflow, `${target.name} @ ${width}px tableOverflow`).toBeLessThanOrEqual(1);
          expect(measured.tdRight, `${target.name} @ ${width}px td stays inside viewport`).toBeLessThanOrEqual(measured.winW + 1);
          expect(measured.wrappedLines, `${target.name} @ ${width}px 72-char token wraps cleanly`).toBeGreaterThanOrEqual(2);
        }
      }
    } finally {
      await context.close();
    }
  });
});
