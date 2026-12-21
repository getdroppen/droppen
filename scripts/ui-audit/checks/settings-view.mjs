// Real `SettingsView` audit check: exercises all 8 settings categories in one
// live view, asserting active category switching (trigger state + header title
// + per-section content marker), renderability, header non-overflow, and zero
// page errors. Content left/right edge alignment across categories is measured
// and recorded in `measurements.json` without gating yet (Voice and Desktop app
// do not use a framed shell today; follow-up work will unify the shell and
// enforce alignment).

const ALL_SETTINGS_SECTIONS = [
  { id: "general", label: "general" },
  { id: "accounts", label: "agents & accounts" },
  { id: "mcp", label: "MCP servers" },
  { id: "voice", label: "voice input" },
  { id: "access", label: "access" },
  { id: "plugins", label: "plugins" },
  { id: "scheduled tasks", label: "scheduled tasks" },
  { id: "desktop app", label: "Desktop app" },
];

export function createSettingsViewCheck(ctx) {
  const { base, out, results, failures, snap } = ctx;

  return async function auditSettingsView(theme, view, context) {
    const page = await context.newPage();
    const pageErrors = [];
    page.on("pageerror", (err) => {
      pageErrors.push(err instanceof Error ? err.message : String(err));
    });

    try {
      await page.goto(`${base}ui-audit/index.html?fixture=settings-view&theme=${theme}&lang=en`);
      await page.evaluate(() => document.fonts.ready);
      const initialSelector =
        view.name === "mobile"
          ? 'header [data-settings-section="general"]'
          : '[data-settings-section="general"]';
      await page.locator(initialSelector).first().waitFor({ state: "visible", timeout: 10_000 });
      await page.waitForTimeout(200);

      const fail = (id, actual, expected) => failures.push({ id, theme, viewport: view.name, actual, expected });
      const sections = [];

      for (const { id, label } of ALL_SETTINGS_SECTIONS) {
        const selector =
          view.name === "mobile"
            ? `header [data-settings-section="${id}"]`
            : `aside [data-settings-section="${id}"], [data-settings-section="${id}"]`;
        const trigger = page.locator(selector).first();
        await trigger.waitFor({ state: "visible", timeout: 5_000 });
        await trigger.click();
        await page.waitForTimeout(180);
        await page.evaluate(
          () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
        );

        const sample = await page.evaluate(({ sectionId, isMobile }) => {
          const round = (n) => +n.toFixed(1);
          const root = document.querySelector("[data-settings-view-fixture]");
          const header = root?.querySelector("header") ?? null;
          const canvas = header?.parentElement ?? null;
          const bodyHost = canvas?.lastElementChild ?? null;
          const sheet = bodyHost?.querySelector("[data-sheet]") ?? null;
          const outerContent = sheet ?? bodyHost?.firstElementChild ?? null;
          const innerContent =
            bodyHost?.querySelector(
              '[data-mcp-section], [data-voice-section], [data-provider-section="accounts"], [data-testid="desktop-app-section"], section',
            ) ?? outerContent;

          const headerRect = header?.getBoundingClientRect() ?? null;
          const canvasRect = canvas?.getBoundingClientRect() ?? null;
          const outerRect = outerContent?.getBoundingClientRect() ?? null;
          const innerRect = innerContent?.getBoundingClientRect() ?? null;

          const titleEl = header?.querySelector("span.font-semibold") ?? null;
          const titleRect = titleEl && titleEl.getBoundingClientRect().width > 0 ? titleEl.getBoundingClientRect() : null;
          const headerTitle = titleEl?.textContent?.trim() ?? null;

          const allTriggers = [...(root?.querySelectorAll("[data-settings-section]") ?? [])];
          const mobileTriggers = allTriggers.filter((el) => header?.contains(el));
          const desktopTriggers = allTriggers.filter((el) => !header?.contains(el));
          const activeMobileIds = mobileTriggers
            .filter((el) => el.getAttribute("aria-selected") === "true" && el.hasAttribute("data-active"))
            .map((el) => el.getAttribute("data-settings-section"));
          const activeDesktopIds = desktopTriggers
            .filter((el) => el.className.includes("!bg-selected"))
            .map((el) => el.getAttribute("data-settings-section"));
          const activeIds = isMobile ? activeMobileIds : activeDesktopIds;
          const triggerActive = activeIds.length === 1 && activeIds[0] === sectionId;

          const hasButtonText = (re) =>
            [...(bodyHost?.querySelectorAll("button") ?? [])].some((b) => re.test(b.textContent ?? ""));
          const sectionMatched = (() => {
            if (!bodyHost) return false;
            switch (sectionId) {
              case "general":
                return Boolean(bodyHost.querySelector('[aria-label="font size"]'));
              case "accounts":
                return Boolean(bodyHost.querySelector('[data-provider-section="accounts"]'));
              case "mcp":
                return Boolean(bodyHost.querySelector("[data-mcp-section]"));
              case "voice":
                return Boolean(bodyHost.querySelector("[data-voice-section]"));
              case "access":
                return Boolean(bodyHost.querySelector('[data-testid="droppen-section"]'));
              case "plugins":
                return hasButtonText(/install from file/i);
              case "scheduled tasks":
                return hasButtonText(/add scheduled task/i);
              case "desktop app":
                return Boolean(bodyHost.querySelector('[data-testid="desktop-app-section"]'));
              default:
                return false;
            }
          })();

          const pickers = [...(header?.querySelectorAll('[data-testid="device-picker"]') ?? [])].filter(
            (el) => el.getBoundingClientRect().width > 0,
          );
          const pickerEl = pickers[0] ?? null;
          const pickerRect = pickerEl?.getBoundingClientRect() ?? null;

          const stripEl = header?.querySelector(".overflow-x-auto") ?? null;
          const stripRect = stripEl && stripEl.getBoundingClientRect().width > 0 ? stripEl.getBoundingClientRect() : null;

          const textLength = (bodyHost?.innerText ?? "").trim().length;
          return {
            section: sectionId,
            rendered: Boolean(outerRect && outerRect.width > 0 && outerRect.height > 20 && textLength > 0),
            triggerActive,
            activeIds,
            headerTitle,
            sectionMatched,
            textLength,
            hasSheet: Boolean(sheet),
            header: header && headerRect
              ? {
                  clientWidth: header.clientWidth,
                  scrollWidth: header.scrollWidth,
                  left: round(headerRect.left),
                  right: round(headerRect.right),
                  bottom: round(headerRect.bottom),
                  viewportWidth: window.innerWidth,
                  titleRight: titleRect ? round(titleRect.right) : null,
                  pickerLeft: pickerRect ? round(pickerRect.left) : null,
                  pickerRight: pickerRect ? round(pickerRect.right) : null,
                  pickerBottom: pickerRect ? round(pickerRect.bottom) : null,
                  stripRight: stripRect ? round(stripRect.right) : null,
                }
              : null,
            edges: canvasRect && outerRect && innerRect
              ? {
                  canvasLeft: round(canvasRect.left),
                  canvasRight: round(canvasRect.right),
                  outerLeft: round(outerRect.left),
                  outerRight: round(outerRect.right),
                  outerWidth: round(outerRect.width),
                  outerInsetLeft: round(outerRect.left - canvasRect.left),
                  outerInsetRight: round(canvasRect.right - outerRect.right),
                  innerLeft: round(innerRect.left),
                  innerRight: round(innerRect.right),
                  innerWidth: round(innerRect.width),
                  innerInsetLeft: round(innerRect.left - canvasRect.left),
                  innerInsetRight: round(canvasRect.right - innerRect.right),
                }
              : null,
          };
        }, { sectionId: id, isMobile: view.name === "mobile" });

        sections.push(sample);

        if (!sample.triggerActive) {
          fail(
            `settings-view.active-trigger.${id}`,
            { activeIds: sample.activeIds },
            `clicked trigger for "${id}" is the sole active section trigger`,
          );
        }
        if (view.name === "desktop" && sample.headerTitle !== label) {
          fail(
            `settings-view.header-title.${id}`,
            sample.headerTitle,
            `desktop header title reads "${label}"`,
          );
        }
        if (!sample.sectionMatched) {
          fail(
            `settings-view.section-marker.${id}`,
            { section: id, textLength: sample.textLength },
            `section "${id}" mounts its own category-specific content`,
          );
        }
        if (!sample.rendered) {
          fail(`settings-view.render.${id}`, sample, `section "${id}" renders non-empty visible content`);
        }
        const h = sample.header;
        if (!h) {
          fail(`settings-view.header-present.${id}`, null, "settings header is rendered");
        } else {
          if (h.scrollWidth > h.clientWidth + 1 || h.right > h.viewportWidth + 1) {
            fail(`settings-view.header-overflow.${id}`, h, "settings header does not overflow horizontally");
          }
          if (h.pickerRight !== null && h.pickerRight > h.right + 1) {
            fail(`settings-view.header-picker-overflow.${id}`, h, "header device picker stays within header right edge");
          }
          if (view.name === "desktop" && h.titleRight !== null && h.pickerLeft !== null && h.titleRight > h.pickerLeft + 1) {
            fail(`settings-view.header-title-picker-overlap.${id}`, h, "desktop title and device picker do not overlap");
          }
          if (view.name === "mobile" && h.stripRight !== null && h.stripRight > h.right + 1) {
            fail(`settings-view.header-strip-overflow.${id}`, h, "mobile category strip stays within header width");
          }
        }
      }

      if (pageErrors.length > 0) {
        fail("settings-view.page-errors", pageErrors, "zero uncaught page errors across all 8 sections");
      }

      // Measurement-only alignment summary (reported, not asserted in this PR).
      const measured = sections.filter((s) => s.edges !== null);
      const outerLefts = measured.map((s) => s.edges.outerLeft);
      const outerRights = measured.map((s) => s.edges.outerRight);
      const edgeSummary = {
        enforced: false,
        sectionsWithSheet: sections.filter((s) => s.hasSheet).map((s) => s.section),
        sectionsWithoutSheet: sections.filter((s) => !s.hasSheet).map((s) => s.section),
        outerLeftSpread: outerLefts.length ? +(Math.max(...outerLefts) - Math.min(...outerLefts)).toFixed(1) : 0,
        outerRightSpread: outerRights.length ? +(Math.max(...outerRights) - Math.min(...outerRights)).toFixed(1) : 0,
        bySection: measured.map((s) => ({
          section: s.section,
          hasSheet: s.hasSheet,
          outerLeft: s.edges.outerLeft,
          outerRight: s.edges.outerRight,
          outerInsetLeft: s.edges.outerInsetLeft,
          outerInsetRight: s.edges.outerInsetRight,
          innerLeft: s.edges.innerLeft,
          innerRight: s.edges.innerRight,
        })),
      };

      await snap(page, { path: `${out}/settings-view-${theme}-${view.name}.png` });
      results.push({
        fixture: "settings-view",
        theme,
        viewport: view.name,
        pageErrors,
        edgeSummary,
        sections,
      });
    } finally {
      await page.close();
    }
  };
}
