// Real `SettingsView` audit check: exercises all 8 settings categories in one
// live view, asserting:
// - active category switching (trigger state + desktop header title + per-section marker);
// - non-empty renderability, header non-overflow, and zero page errors;
// - zero drafting Sheet / registration marks inside Settings;
// - consistent left & right content column edges across all 8 categories (desktop & mobile);
// - desktop SettingRow controls flush to their group box's right edge (V7) and mobile rows stacked;
// - 24px borderless DevicePicker in the desktop left panel header (untruncated long hostname).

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
          const sheetCount = bodyHost?.querySelectorAll("[data-sheet]").length ?? 0;
          const regmarkCount = root?.querySelectorAll("[data-regmark]").length ?? 0;
          const settingsPage = bodyHost?.querySelector("[data-settings-page]") ?? null;
          const settingsColumn = bodyHost?.querySelector("[data-settings-column]") ?? null;
          const outerContent = settingsColumn ?? bodyHost?.firstElementChild ?? null;
          const innerContent =
            bodyHost?.querySelector(
              '[data-settings-group-box], [data-mcp-section], [data-voice-section], [data-provider-section="accounts"], [data-testid="desktop-app-section"], section',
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

          // Measure visible DevicePicker (desktop: in left PanelHeader; mobile: in header below tabs).
          const visiblePickers = [...(root?.querySelectorAll('[data-testid="device-picker"]') ?? [])].filter(
            (el) => el.getBoundingClientRect().width > 0,
          );
          const pickerEl = visiblePickers[0] ?? null;
          const pickerRect = pickerEl?.getBoundingClientRect() ?? null;
          const pickerStyle = pickerEl ? getComputedStyle(pickerEl) : null;
          const pickerLabel = pickerEl?.querySelector("[data-device-label]") ?? null;
          const pickerInHeader = Boolean(pickerEl && header?.contains(pickerEl));
          const pickerInPanel = Boolean(pickerEl && root?.querySelector("aside")?.contains(pickerEl));
          const panelHeaderRect = root?.querySelector("aside > div")?.getBoundingClientRect() ?? null;

          // Measure SettingRow right-edge alignment (desktop) and stacking (mobile).
          const settingRows = [...(bodyHost?.querySelectorAll("[data-settings-group-box] [data-setting-row]") ?? [])].map((row) => {
            const box = row.closest("[data-settings-group-box]");
            const boxRect = box?.getBoundingClientRect();
            const rowStyle = getComputedStyle(row);
            const padRight = parseFloat(rowStyle.paddingRight) || 0;
            const boxBorderRight = box ? parseFloat(getComputedStyle(box).borderRightWidth) || 0 : 0;
            const expectedControlRight = boxRect ? round(boxRect.right - boxBorderRight - padRight) : null;
            const controlWrap = row.querySelector("[data-setting-control]");
            const controlEl = controlWrap?.firstElementChild ?? controlWrap;
            const labelEl = row.firstElementChild;
            const controlRect = controlEl?.getBoundingClientRect() ?? null;
            const labelRect = labelEl?.getBoundingClientRect() ?? null;
            return {
              controlRight: controlRect ? round(controlRect.right) : null,
              expectedControlRight,
              deltaRight:
                controlRect && expectedControlRight !== null
                  ? round(Math.abs(controlRect.right - expectedControlRight))
                  : null,
              stacked: Boolean(controlRect && labelRect && controlRect.top >= labelRect.bottom - 1),
            };
          });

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
            hasSettingsPage: Boolean(settingsPage),
            sheetCount,
            regmarkCount,
            settingRows,
            devicePicker: pickerEl && pickerRect && pickerStyle
              ? {
                  height: round(pickerRect.height),
                  borderTopWidth: pickerStyle.borderTopWidth,
                  right: round(pickerRect.right),
                  inPanel: pickerInPanel,
                  inHeader: pickerInHeader,
                  panelHeaderRight: panelHeaderRect ? round(panelHeaderRect.right) : null,
                  labelScrollWidth: pickerLabel ? pickerLabel.scrollWidth : null,
                  labelClientWidth: pickerLabel ? pickerLabel.clientWidth : null,
                  labelText: pickerLabel?.textContent?.trim() ?? null,
                }
              : null,
            header: header && headerRect
              ? {
                  clientWidth: header.clientWidth,
                  scrollWidth: header.scrollWidth,
                  left: round(headerRect.left),
                  right: round(headerRect.right),
                  bottom: round(headerRect.bottom),
                  viewportWidth: window.innerWidth,
                  titleRight: titleRect ? round(titleRect.right) : null,
                  pickerLeft: pickerInHeader && pickerRect ? round(pickerRect.left) : null,
                  pickerRight: pickerInHeader && pickerRect ? round(pickerRect.right) : null,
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

        if (!sample.hasSettingsPage) {
          fail(`settings-view.page-shell.${id}`, sample.hasSettingsPage, `section "${id}" renders inside SettingsPage`);
        }
        if (sample.sheetCount > 0 || sample.regmarkCount > 0) {
          fail(
            `settings-view.no-sheet.${id}`,
            { sheetCount: sample.sheetCount, regmarkCount: sample.regmarkCount },
            "no drafting Sheet or registration marks in Settings",
          );
        }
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
          if (view.name === "mobile" && h.stripRight !== null && h.stripRight > h.right + 1) {
            fail(`settings-view.header-strip-overflow.${id}`, h, "mobile category strip stays within header width");
          }
        }

        // SettingRow alignment: desktop controls flush right (V7); mobile rows stacked (<36rem).
        for (const row of sample.settingRows) {
          if (row.deltaRight === null) continue;
          if (view.name === "desktop" && row.deltaRight > 1.5) {
            fail(`settings-view.control-right-edge.${id}`, row, "SettingRow control flush to group box inner right edge (<= 1.5px)");
          }
          if (view.name === "mobile" && !row.stacked) {
            fail(`settings-view.mobile-stacked.${id}`, row, "SettingRow stacks control below label on <36rem viewport");
          }
        }
      }

      // DevicePicker checks (24px borderless ghost, desktop in left PanelHeader, untruncated long hostname).
      const dp = sections[0]?.devicePicker ?? null;
      if (!dp) {
        fail("settings-view.device-picker.present", null, "multi-device fixture renders visible DevicePicker");
      } else {
        if (Math.abs(dp.height - 24) > 1 || dp.borderTopWidth !== "0px") {
          fail("settings-view.device-picker.style", dp, "24px height and borderless ghost trigger");
        }
        if (view.name === "desktop") {
          if (!dp.inPanel || dp.inHeader) {
            fail("settings-view.device-picker.placement", dp, "desktop DevicePicker sits in left PanelHeader, not right header");
          }
          if (dp.panelHeaderRight !== null && dp.right > dp.panelHeaderRight + 1) {
            fail("settings-view.device-picker.panel-overflow", dp, "DevicePicker stays inside left PanelHeader");
          }
          if (dp.labelClientWidth === null || dp.labelClientWidth <= 160) {
            fail("settings-view.device-picker.unbounded", dp, "DevicePicker label exceeds the old 160px (max-w-40) cap");
          }
          // In zh-CN ("设置" title), the 29-char synthetic hostname fits completely with zero truncation.
          const zhPage = await context.newPage();
          try {
            await zhPage.goto(`${base}ui-audit/index.html?fixture=settings-view&theme=${theme}&lang=zh-CN`);
            await zhPage.locator('aside [data-testid="device-picker"]').first().waitFor({ state: "visible", timeout: 10_000 });
            await zhPage.evaluate(() => document.fonts.ready);
            await zhPage.waitForTimeout(100);
            const zhDp = await zhPage.evaluate(() => {
              const picker = document.querySelector('aside [data-testid="device-picker"]');
              const label = picker?.querySelector("[data-device-label]") ?? null;
              return label
                ? {
                    labelScrollWidth: label.scrollWidth,
                    labelClientWidth: label.clientWidth,
                    labelText: label.textContent?.trim() ?? null,
                  }
                : null;
            });
            if (!zhDp || zhDp.labelScrollWidth > zhDp.labelClientWidth + 1) {
              fail("settings-view.device-picker.no-truncation", zhDp, "long synthetic hostname is not truncated in left PanelHeader");
            }
          } finally {
            await zhPage.close();
          }
        } else if (!dp.inHeader) {
          fail("settings-view.device-picker.mobile-placement", dp, "mobile DevicePicker sits below category strip in header");
        }
      }

      if (pageErrors.length > 0) {
        fail("settings-view.page-errors", pageErrors, "zero uncaught page errors across all 8 sections");
      }

      // Enforced 8-category left/right edge alignment (desktop 1440 & mobile 390).
      const measured = sections.filter((s) => s.edges !== null);
      const outerLefts = measured.map((s) => s.edges.outerLeft);
      const outerRights = measured.map((s) => s.edges.outerRight);
      const outerLeftSpread = outerLefts.length ? +(Math.max(...outerLefts) - Math.min(...outerLefts)).toFixed(1) : 0;
      const outerRightSpread = outerRights.length ? +(Math.max(...outerRights) - Math.min(...outerRights)).toFixed(1) : 0;
      const edgeSummary = {
        enforced: true,
        outerLeftSpread,
        outerRightSpread,
        bySection: measured.map((s) => ({
          section: s.section,
          outerLeft: s.edges.outerLeft,
          outerRight: s.edges.outerRight,
          outerInsetLeft: s.edges.outerInsetLeft,
          outerInsetRight: s.edges.outerInsetRight,
          innerLeft: s.edges.innerLeft,
          innerRight: s.edges.innerRight,
        })),
      };

      if (outerLeftSpread > 1 || outerRightSpread > 1) {
        fail("settings-view.edge-alignment", edgeSummary, "all 8 categories share identical left and right column edges (spread <= 1px)");
      }

      await snap(page, { path: `${out}/settings-view-${theme}-${view.name}.png` });
      results.push({
        fixture: "settings-view",
        theme,
        viewport: view.name,
        pageErrors,
        devicePicker: dp,
        edgeSummary,
        sections,
      });
    } finally {
      await page.close();
    }
  };
}
