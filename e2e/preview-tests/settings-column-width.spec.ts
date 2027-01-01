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
const FULLWIDTH_15_CHAR_PATH = "/Users/alex/ドキュメント資料アーカイブ保管庫/projects";
const UNBROKEN_72_CHAR_PATH = `/Users/alex/share/${UNBROKEN_72_CHAR_TOKEN}/projects`;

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

    const textRects = [...selRange.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
    const maxTextRight = textRects.length ? Math.max(...textRects.map((r) => r.right)) : 0;
    const pageEl = document.querySelector("[data-settings-page]") as HTMLElement | null;

    return {
      lineText,
      fullText,
      selected,
      labelTop,
      labelBottom,
      firstPathLineTop: lines[0]?.top ?? 0,
      lines: lines.map((l) => l.text),
      lineWidth: Math.round(lineEl.getBoundingClientRect().width),
      lineRight: +lineEl.getBoundingClientRect().right.toFixed(1),
      pageRight: pageEl ? +pageEl.getBoundingClientRect().right.toFixed(1) : window.innerWidth,
      maxTextRight: +maxTextRight.toFixed(1),
      overflow: document.documentElement.scrollWidth - window.innerWidth,
      pageOverflow: pageEl ? pageEl.scrollWidth - pageEl.clientWidth : 0,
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
  test("managed config dir stays on its own line, moves intact before wrapping, matches browser Find, and copies verbatim across 4 locales", async ({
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
        expect(wide.overflow, `${lang} @ 1920px no doc overflow`).toBeLessThanOrEqual(1);
        expect(wide.pageOverflow, `${lang} @ 1920px no page overflow`).toBeLessThanOrEqual(1);
        expect(wide.maxTextRight, `${lang} @ 1920px text stays inside line frame`).toBeLessThanOrEqual(wide.lineRight + 1);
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

      // 390px phone context: whole path moves below label, wraps cleanly inside its frame, and copies verbatim.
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
        expect(mobile.overflow, `${lang} @ 390px no doc overflow`).toBeLessThanOrEqual(1);
        expect(mobile.pageOverflow, `${lang} @ 390px no page overflow`).toBeLessThanOrEqual(1);
        expect(mobile.maxTextRight, `${lang} @ 390px text stays inside line frame`).toBeLessThanOrEqual(mobile.lineRight + 1);
        expect(mobile.maxTextRight, `${lang} @ 390px text stays inside page frame`).toBeLessThanOrEqual(mobile.pageRight + 1);
        if (browserName === "chromium") {
          expect(await windowFindText(page, EXPECTED_LONG_MANAGED_DIR), `${lang} @ 390px Chromium window.find(full path)`).toBe(true);
          expect(await windowFindText(page, "share/remote-hand"), `${lang} @ 390px Chromium window.find(cross-segment)`).toBe(true);
        }
      } finally {
        await mobileContext.close();
      }
    }
  });

  // Runs on BOTH desktop-chromium and mobile-webkit: verifies text right edge never clips or
  // overflows its containing box across regular, 72-char unbroken, and 15-char fullwidth paths
  // at 390/320px and 100%/125% font scale in `en` and `ja`, for both table and inline mounts.
  test("BreakablePath never clips past its frame or overflows across regular, unbroken, and fullwidth paths at 390/320 and 100%/125%", async ({
    browser,
    browserName,
    baseURL,
  }) => {
    const testLocales = [
      { lang: "en", locale: "en-US" },
      { lang: "ja", locale: "ja-JP" },
    ] as const;

    // 1) Table mount (General -> Server Info): all 3 paths rendered simultaneously in real SettingsTableRows.
    for (const { lang, locale } of testLocales) {
      const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale });
      await ctx.addInitScript((paths) => {
        (window as unknown as { __previewSettingsPaths?: Record<string, string> }).__previewSettingsPaths = paths;
      }, {
        homeDir: EXPECTED_LONG_MANAGED_DIR,
        claudeDir: FULLWIDTH_15_CHAR_PATH,
        codexDir: UNBROKEN_72_CHAR_PATH,
      });
      try {
        const page = await ctx.newPage();
        await page.goto(`${baseURL}/settings?section=general&scenario=settings-general&theme=light&lang=${lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("table [data-breakable-path]").first()).toBeVisible();

        if (browserName === "chromium") {
          for (const [label, full, cross] of [
            ["regular", EXPECTED_LONG_MANAGED_DIR, "share/remote-hand"],
            ["fullwidth", FULLWIDTH_15_CHAR_PATH, "alex/ドキュメント"],
            ["unbroken-72", UNBROKEN_72_CHAR_PATH, `share/${UNBROKEN_72_CHAR_TOKEN.slice(0, 12)}`],
          ] as const) {
            expect(await windowFindText(page, full), `table ${lang} ${label} window.find(full)`).toBe(true);
            expect(await windowFindText(page, cross), `table ${lang} ${label} window.find(cross)`).toBe(true);
          }
        }

        for (const [width, scale] of [
          [390, "100%"],
          [390, "125%"],
          [320, "100%"],
          [320, "125%"],
        ] as const) {
          await page.setViewportSize({ width, height: 844 });
          await page.evaluate((fontScale) => {
            document.documentElement.style.fontSize = fontScale;
          }, scale);
          await page.waitForTimeout(40);

          const measured = await page.evaluate(() => {
            const pageEl = document.querySelector("[data-settings-page]") as HTMLElement;
            const table = document.querySelector("table") as HTMLElement;
            const groupBox = table.closest("[data-settings-group-box]") as HTMLElement;
            const boxRight = groupBox.getBoundingClientRect().right;
            const paths = [...table.querySelectorAll<HTMLElement>("[data-breakable-path]")].map((el) => {
              const range = document.createRange();
              range.selectNodeContents(el);
              const rects = [...range.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
              const sel = window.getSelection()!;
              sel.removeAllRanges();
              sel.addRange(range);
              const selected = sel.toString();
              sel.removeAllRanges();
              return {
                text: el.textContent ?? "",
                selected,
                maxTextRight: rects.length ? +Math.max(...rects.map((r) => r.right)).toFixed(1) : 0,
              };
            });
            return {
              boxRight: +boxRight.toFixed(1),
              docOverflow: document.documentElement.scrollWidth - window.innerWidth,
              pageOverflow: pageEl.scrollWidth - pageEl.clientWidth,
              paths,
            };
          });

          expect(measured.paths.length).toBe(3);
          expect(measured.docOverflow, `table ${lang} @ ${width}px ${scale} docOverflow`).toBeLessThanOrEqual(1);
          expect(measured.pageOverflow, `table ${lang} @ ${width}px ${scale} pageOverflow`).toBeLessThanOrEqual(1);
          for (const entry of measured.paths) {
            expect(entry.selected, `table ${lang} @ ${width}px ${scale} verbatim copy`).toBe(entry.text);
            // Measure actual glyph right edge against the overflow-hidden group box to catch clipping.
            expect(
              entry.maxTextRight,
              `table ${lang} @ ${width}px ${scale} text right (${entry.maxTextRight}) must stay inside box (${measured.boxRight}) for ${entry.text.slice(0, 32)}`,
            ).toBeLessThanOrEqual(measured.boxRight + 1);
          }
        }
      } finally {
        await ctx.close();
      }
    }

    // 2) Inline mount (Accounts managed config dir): check fullwidth & 72-char unbroken paths
    // at 390/320px and 100%/125% (measuring both text right edge and settings-page scroll overflow).
    const inlineCases = [
      { lang: "ja", locale: "ja-JP", path: FULLWIDTH_15_CHAR_PATH, cross: "alex/ドキュメント" },
      { lang: "en", locale: "en-US", path: UNBROKEN_72_CHAR_PATH, cross: `share/${UNBROKEN_72_CHAR_TOKEN.slice(0, 12)}` },
    ] as const;

    for (const c of inlineCases) {
      const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: c.locale });
      await ctx.addInitScript((dir) => {
        (window as unknown as { __previewSettingsPaths?: Record<string, string> }).__previewSettingsPaths = {
          claudeManagedDir: dir,
        };
      }, c.path);
      try {
        const page = await ctx.newPage();
        await page.goto(`${baseURL}/settings?section=accounts&scenario=accounts-quota-layout&theme=light&lang=${c.lang}&chrome=0`, {
          waitUntil: "networkidle",
        });
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("[data-managed-dir-path]")).toBeVisible();

        if (browserName === "chromium") {
          expect(await windowFindText(page, c.path), `inline ${c.lang} window.find(full)`).toBe(true);
          expect(await windowFindText(page, c.cross), `inline ${c.lang} window.find(cross)`).toBe(true);
        }

        // Note: on base, Accounts at 320px + 125% already has a pre-existing 65px pageOverflow
        // from unrelated account-row controls, so we skip `pageOverflow` on that single cell while
        // still asserting the path's own text right edge stays inside its line and viewport.
        for (const [width, scale] of [
          [390, "100%"],
          [390, "125%"],
          [320, "100%"],
          [320, "125%"],
        ] as const) {
          await page.setViewportSize({ width, height: 844 });
          await page.evaluate((fontScale) => {
            document.documentElement.style.fontSize = fontScale;
          }, scale);
          await page.waitForTimeout(40);

          const m = await inspectManagedPath(page);
          expect(m.fullText).toBe(c.path);
          expect(m.selected, `inline ${c.lang} @ ${width}px ${scale} verbatim copy`).toBe(c.path);
          expect(m.maxTextRight, `inline ${c.lang} @ ${width}px ${scale} text stays inside line`).toBeLessThanOrEqual(m.lineRight + 1);
          expect(m.maxTextRight, `inline ${c.lang} @ ${width}px ${scale} text stays inside page`).toBeLessThanOrEqual(m.pageRight + 1);
          if (!(width === 320 && scale === "125%")) {
            expect(m.pageOverflow, `inline ${c.lang} @ ${width}px ${scale} pageOverflow`).toBeLessThanOrEqual(1);
            expect(m.overflow, `inline ${c.lang} @ ${width}px ${scale} docOverflow`).toBeLessThanOrEqual(1);
          }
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
