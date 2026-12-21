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

          // Measure visible DevicePicker (desktop: own row under left PanelHeader; mobile: in header below tabs).
          const visiblePickers = [...(root?.querySelectorAll('[data-testid="device-picker"]') ?? [])].filter(
            (el) => el.getBoundingClientRect().width > 0,
          );
          const pickerEl = visiblePickers[0] ?? null;
          const pickerRect = pickerEl?.getBoundingClientRect() ?? null;
          const pickerStyle = pickerEl ? getComputedStyle(pickerEl) : null;
          const pickerLabel = pickerEl?.querySelector("[data-device-label]") ?? null;
          const pickerInHeader = Boolean(pickerEl && header?.contains(pickerEl));
          const panelEl = root?.querySelector("aside") ?? null;
          const pickerInPanel = Boolean(pickerEl && panelEl?.contains(pickerEl));
          const panelRect = panelEl?.getBoundingClientRect() ?? null;
          const panelHeaderRect = root?.querySelector("aside > div")?.getBoundingClientRect() ?? null;

          // Verify unified SettingsHeader (accounts, ACP/chat, MCP) and headings align with column edges.
          const firstContentEl =
            [
              ...(bodyHost?.querySelectorAll(
                "[data-settings-header], [data-settings-heading], [data-settings-group-box], [data-voice-section] p, [data-settings-column] p",
              ) ?? []),
            ].find((el) => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0) ?? null;
          const firstContentRect = firstContentEl?.getBoundingClientRect() ?? null;
          const contentHeaderEdges = [...(bodyHost?.querySelectorAll("[data-settings-header]") ?? [])].map((hdr) => {
            const h2 = hdr.querySelector("h2");
            const h2Style = h2 ? getComputedStyle(h2) : null;
            const hdrStyle = getComputedStyle(hdr);
            const leadRect = (h2?.previousElementSibling ?? h2)?.getBoundingClientRect() ?? null;
            const trailing =
              hdr.querySelector("[data-add-entry]") ??
              hdr.querySelector("[data-mcp-import]") ??
              hdr.querySelector("[data-mcp-add]") ??
              hdr.querySelector('[data-signal]') ??
              null;
            const trailingRect = trailing && trailing.getBoundingClientRect().width > 0 ? trailing.getBoundingClientRect() : null;
            const kind = hdr.hasAttribute("data-agents-header")
              ? "agents-header"
              : hdr.hasAttribute("data-mcp-header")
                ? "mcp-header"
                : `provider-header:${hdr.getAttribute("data-provider-header") ?? ""}`;
            return {
              kind,
              fontSize: h2Style?.fontSize ?? null,
              fontWeight: h2Style?.fontWeight ?? null,
              borderBottomWidth: hdrStyle.borderBottomWidth,
              deltaLeft: leadRect && outerRect ? round(Math.abs(leadRect.left - outerRect.left)) : null,
              deltaRight:
                trailingRect && outerRect && (!isMobile || kind !== "mcp-header")
                  ? round(Math.abs(trailingRect.right - outerRect.right))
                  : null,
            };
          });
          const settingsHeadings = [...(bodyHost?.querySelectorAll("[data-settings-heading]") ?? [])]
            .filter((el) => el.getBoundingClientRect().width > 0)
            .map((el) => {
              const s = getComputedStyle(el);
              return { fontSize: s.fontSize, fontWeight: s.fontWeight, textTransform: s.textTransform };
            });
          const labelCapsCount = bodyHost?.querySelectorAll(".label-caps").length ?? 0;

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

          // Measure framed settings list invariants for list-bearing categories.
          const listSelectorBySection = {
            accounts: "[data-account-list]",
            mcp: "[data-mcp-list]",
            access: "[data-sessions-list]",
            "scheduled tasks": "[data-scheduled-tasks-list]",
          };
          const listSel = listSelectorBySection[sectionId] ?? null;
          const listEl = listSel ? bodyHost?.querySelector(listSel) ?? null : null;
          const listAudit = listSel
            ? (() => {
                if (!listEl) return { present: false };
                const box = listEl.parentElement?.parentElement ?? null;
                const boxRect = box?.getBoundingClientRect() ?? null;
                const boxStyle = box ? getComputedStyle(box) : null;
                const rows = [...listEl.querySelectorAll(":scope > li")];
                const summaries = [...listEl.querySelectorAll(":scope > li > [data-list-summary]")];
                const rowEdgeDeltas = boxRect && boxStyle
                  ? rows.map((row) => {
                      const r = row.getBoundingClientRect();
                      const borderL = parseFloat(boxStyle.borderLeftWidth) || 0;
                      const borderR = parseFloat(boxStyle.borderRightWidth) || 0;
                      return {
                        deltaLeft: round(Math.abs(r.left - (boxRect.left + borderL))),
                        deltaRight: round(Math.abs(r.right - (boxRect.right - borderR))),
                        overflow: row.scrollWidth > row.clientWidth + 1,
                      };
                    })
                  : [];
                const sessionTables =
                  sectionId === "access"
                    ? [...(bodyHost?.querySelectorAll("section") ?? [])]
                        .filter((s) => s.querySelector("[data-sessions-list]") || /signed-in devices/i.test(s.textContent ?? ""))
                        .reduce((count, s) => count + s.querySelectorAll("table").length, 0)
                    : 0;
                const sessionSeenFonts =
                  sectionId === "access"
                    ? [...listEl.querySelectorAll("[data-session-seen]")].map((el) => {
                        const s = getComputedStyle(el);
                        return { fontFamily: s.fontFamily, fontSize: s.fontSize };
                      })
                    : null;
                const accountColumns =
                  sectionId === "accounts" && !isMobile
                    ? rows.map((row) => {
                        const hb = row.querySelector("[data-drag-handle]")?.getBoundingClientRect() ?? null;
                        const tb = row.querySelector("[data-account-type]")?.getBoundingClientRect() ?? null;
                        const mb = row.querySelector("[data-account-main]")?.getBoundingClientRect() ?? null;
                        return {
                          id: row.getAttribute("data-account-row"),
                          handleGap: hb && tb ? round(tb.left - hb.right) : null,
                          typeWidth: tb ? round(tb.width) : null,
                          mainLeft: mb ? round(mb.left) : null,
                          gap: tb && mb ? round(mb.left - tb.right) : null,
                        };
                      })
                    : null;
                const taskErrors =
                  sectionId === "scheduled tasks"
                    ? [...listEl.querySelectorAll("[data-task-error]")].map((el) => {
                        const rect = el.getBoundingClientRect();
                        const panel = el.closest("[data-list-panel]");
                        const inStatus = Boolean(el.closest("[data-list-status]"));
                        const panelRect = panel?.getBoundingClientRect() ?? null;
                        return {
                          inPanel: Boolean(panel),
                          inStatus,
                          width: round(rect.width),
                          panelWidth: panelRect ? round(panelRect.width) : null,
                        };
                      })
                    : null;
                return {
                  present: true,
                  boxTag: box?.tagName ?? null,
                  boxRadius: boxStyle?.borderTopLeftRadius ?? null,
                  boxBorderWidth: boxStyle?.borderTopWidth ?? null,
                  boxShadow: boxStyle?.boxShadow ?? null,
                  boxOverflow: box ? box.scrollWidth > box.clientWidth + 1 || (boxRect ? boxRect.right > window.innerWidth + 1 : false) : false,
                  listOverflow: listEl.scrollWidth > listEl.clientWidth + 1,
                  rowCount: rows.length,
                  summaryCount: summaries.length,
                  rowEdgeDeltas,
                  sessionTables,
                  sessionSeenFonts,
                  accountColumns,
                  taskErrors,
                };
              })()
            : null;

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
            listAudit,
            firstContentEdge:
              firstContentRect && outerRect
                ? {
                    left: round(firstContentRect.left),
                    columnLeft: round(outerRect.left),
                    deltaLeft: round(Math.abs(firstContentRect.left - outerRect.left)),
                  }
                : null,
            contentHeaderEdges,
            settingsHeadings,
            labelCapsCount,
            devicePicker: pickerEl && pickerRect && pickerStyle
              ? {
                  height: round(pickerRect.height),
                  borderTopWidth: pickerStyle.borderTopWidth,
                  top: round(pickerRect.top),
                  right: round(pickerRect.right),
                  inPanel: pickerInPanel,
                  inHeader: pickerInHeader,
                  belowPanelHeader: Boolean(panelHeaderRect && pickerRect.top >= panelHeaderRect.bottom - 1),
                  panelRight: panelRect ? round(panelRect.right) : null,
                  panelHeaderBottom: panelHeaderRect ? round(panelHeaderRect.bottom) : null,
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

        // Framed settings list checks (accounts, mcp, access, scheduled tasks).
        if (sample.listAudit) {
          const la = sample.listAudit;
          if (!la.present || la.rowCount < 1 || la.summaryCount !== la.rowCount) {
            fail(
              `settings-view.list-row.${id}`,
              la,
              `section "${id}" renders rows with shared List/ListRow ([data-list-summary])`,
            );
          } else {
            if (la.boxRadius !== "6px" || la.boxBorderWidth !== "1px" || la.boxShadow !== "none") {
              fail(
                `settings-view.list-box.${id}`,
                { radius: la.boxRadius, borderWidth: la.boxBorderWidth, shadow: la.boxShadow },
                `section "${id}" list sits inside a flat 6px/1px framed group box with no shadow`,
              );
            }
            if (la.sessionTables > 0) {
              fail(`settings-view.sessions-no-table`, la.sessionTables, "signed-in devices list uses ListRow, not <table>");
            }
            if (la.sessionSeenFonts) {
              const badFonts = la.sessionSeenFonts.filter(
                (f) => f.fontSize !== "11px" || !/mono/i.test(f.fontFamily),
              );
              if (la.sessionSeenFonts.length === 0 || badFonts.length > 0) {
                fail(
                  "settings-view.sessions-seen-mono",
                  la.sessionSeenFonts,
                  "session seen timestamp renders in 11px monospace matching created/expiry timestamps",
                );
              }
            }
            if (la.accountColumns) {
              const badWidths = la.accountColumns.filter(
                (c) =>
                  c.handleGap === null ||
                  Math.abs(c.handleGap - 12) > 1 ||
                  c.typeWidth === null ||
                  Math.abs(c.typeWidth - 136) > 1 ||
                  c.gap === null ||
                  Math.abs(c.gap - 12) > 1,
              );
              const mainLefts = la.accountColumns.map((c) => c.mainLeft).filter((v) => v !== null);
              if (badWidths.length > 0 || mainLefts.length !== la.accountColumns.length || Math.max(...mainLefts) - Math.min(...mainLefts) > 1) {
                fail(
                  "settings-view.accounts-fixed-columns",
                  la.accountColumns,
                  "desktop account rows keep 12px handle gap, fixed 136px (8.5rem) type column, 12px gap, and identical main column left edge",
                );
              }
            }
            if (la.taskErrors) {
              const badErrors = la.taskErrors.filter(
                (e) => !e.inPanel || e.inStatus || (view.name === "desktop" && e.width < 300),
              );
              if (la.taskErrors.length === 0 || badErrors.length > 0) {
                fail(
                  "settings-view.schedule-error-panel",
                  la.taskErrors,
                  "scheduled task error renders full-width inside ListRow panel, not inside narrow status column",
                );
              }
            }
            if (la.boxOverflow || la.listOverflow || la.rowEdgeDeltas.some((d) => d.overflow)) {
              fail(`settings-view.list-overflow.${id}`, la, `section "${id}" list has zero horizontal overflow`);
            }
            if (la.rowEdgeDeltas.some((d) => d.deltaLeft > 1.5 || d.deltaRight > 1.5)) {
              fail(
                `settings-view.list-row-edges.${id}`,
                la.rowEdgeDeltas,
                `section "${id}" ListRow edges align flush with the group box inner edges (<= 1.5px)`,
              );
            }
          }
        }

        // Zero nested boxes in expanded limit log (accounts), account delete confirm alignment, and schedule edit/add forms.
        if (id === "accounts") {
          const firstMenu = page.locator('[data-account-list] [data-testid^="actions-account-"]').first();
          if (await firstMenu.count()) {
            await firstMenu.click();
            const removeItem = page.locator('[role="menuitem"]', { hasText: /delete account/i }).first();
            await removeItem.waitFor({ state: "visible", timeout: 5_000 });
            await removeItem.click();
            await page.waitForSelector("[data-account-delete-confirm]", { timeout: 5_000 });
            const confirmCheck = await page.evaluate(() => {
              const confirm = document.querySelector("[data-account-delete-confirm]");
              const row = confirm?.closest("[data-account-row]") ?? null;
              const main = row?.querySelector("[data-account-main]") ?? null;
              if (!confirm || !main) return null;
              const cr = confirm.getBoundingClientRect();
              const mr = main.getBoundingClientRect();
              return {
                confirmLeft: +cr.left.toFixed(1),
                mainLeft: +mr.left.toFixed(1),
                deltaLeft: +Math.abs(cr.left - mr.left).toFixed(1),
              };
            });
            sample.accountDeleteConfirm = confirmCheck;
            if (!confirmCheck || confirmCheck.deltaLeft > 1.5) {
              fail(
                "settings-view.account-confirm-align",
                confirmCheck,
                "account delete confirmation panel aligns its left edge with the main column (<= 1.5px)",
              );
            }
            const cancelBtn = page.locator("[data-account-delete-confirm] button", { hasText: /^cancel$/i }).first();
            if (await cancelBtn.count()) await cancelBtn.click();
          }

          const logBtn = page.locator("[data-limit-log] button[aria-expanded]").first();
          if (await logBtn.count()) {
            await logBtn.click();
            await page.waitForSelector("[data-limit-log] ul", { timeout: 5_000 });
            const logCheck = await page.evaluate(() => {
              const ul = document.querySelector("[data-limit-log] ul");
              if (!ul) return null;
              const s = getComputedStyle(ul);
              return {
                borderTopWidth: s.borderTopWidth,
                borderLeftWidth: s.borderLeftWidth,
                borderRightWidth: s.borderRightWidth,
                borderBottomWidth: s.borderBottomWidth,
                borderRadius: s.borderTopLeftRadius,
              };
            });
            sample.limitLogExpanded = logCheck;
            if (
              !logCheck ||
              logCheck.borderTopWidth !== "1px" ||
              logCheck.borderLeftWidth !== "0px" ||
              logCheck.borderRightWidth !== "0px" ||
              logCheck.borderBottomWidth !== "0px" ||
              logCheck.borderRadius !== "0px"
            ) {
              fail(
                "settings-view.no-nested-box.limit-log",
                logCheck,
                "expanded limit log uses border-t divider only with zero nested box",
              );
            }
            await logBtn.click();
          }
        }
        if (id === "scheduled tasks") {
          const editBtn = page.locator('[data-scheduled-tasks-list] button[aria-label="edit task"]').first();
          if (await editBtn.count()) {
            await editBtn.click();
            await page.waitForSelector('[data-task-form="edit"]', { timeout: 5_000 });
            const editCheck = await page.evaluate(() => {
              const form = document.querySelector('[data-task-form="edit"]');
              const panel = form?.closest("[data-list-panel]") ?? null;
              if (!form) return null;
              const fs = getComputedStyle(form);
              const ps = panel ? getComputedStyle(panel) : null;
              return {
                inPanel: Boolean(panel),
                panelBorderTop: ps?.borderTopWidth ?? null,
                formBorderTop: fs.borderTopWidth,
                formBorderLeft: fs.borderLeftWidth,
                formRadius: fs.borderTopLeftRadius,
                formOverflow: form.scrollWidth > form.clientWidth + 1,
              };
            });
            sample.scheduleEdit = editCheck;
            if (
              !editCheck ||
              !editCheck.inPanel ||
              editCheck.panelBorderTop !== "1px" ||
              editCheck.formBorderTop !== "0px" ||
              editCheck.formBorderLeft !== "0px" ||
              editCheck.formRadius !== "0px" ||
              editCheck.formOverflow
            ) {
              fail(
                "settings-view.no-nested-box.schedule-edit",
                editCheck,
                "inline scheduled task edit form renders inside ListRow border-t panel with zero nested box and zero overflow",
              );
            }
            const cancelBtn = page.locator('[data-task-form="edit"] button', { hasText: /^cancel$/i }).first();
            if (await cancelBtn.count()) await cancelBtn.click();
          }
          const addBtn = page.locator("button", { hasText: /add scheduled task/i }).first();
          if (await addBtn.count()) {
            await addBtn.click();
            await page.waitForSelector('[data-task-form="add"]', { timeout: 5_000 });
            const addCheck = await page.evaluate(() => {
              const form = document.querySelector('[data-task-form="add"]');
              const listBox = document.querySelector("[data-settings-group-box]");
              if (!form) return null;
              const s = getComputedStyle(form);
              return {
                paddingTop: parseFloat(s.paddingTop),
                paddingLeft: parseFloat(s.paddingLeft),
                backgroundColor: s.backgroundColor,
                cardBg: listBox ? getComputedStyle(listBox).backgroundColor : null,
                borderTopWidth: s.borderTopWidth,
                borderRadius: s.borderTopLeftRadius,
              };
            });
            sample.scheduleAdd = addCheck;
            const expectedPad = view.name === "mobile" ? 12 : 16;
            if (
              !addCheck ||
              addCheck.paddingTop !== expectedPad ||
              addCheck.paddingLeft !== expectedPad ||
              addCheck.backgroundColor !== addCheck.cardBg ||
              addCheck.borderTopWidth !== "1px" ||
              addCheck.borderRadius !== "6px"
            ) {
              fail(
                "settings-view.schedule-add-form-chrome",
                addCheck,
                `add scheduled task form matches framed group box (bg-card, ${expectedPad}px padding, 1px 6px outer border)`,
              );
            }
            const cancelBtn = page.locator('[data-task-form="add"] button', { hasText: /^cancel$/i }).first();
            if (await cancelBtn.count()) await cancelBtn.click();
          }
        }

        // First heading/header/box inside each category aligns with the column's left edge (<= 2.5px).
        if (!sample.firstContentEdge || sample.firstContentEdge.deltaLeft > 2.5) {
          fail(
            `settings-view.first-content-edge.${id}`,
            sample.firstContentEdge,
            `section "${id}" first heading or box aligns with column left edge (<= 2.5px)`,
          );
        }
        if (sample.labelCapsCount > 0) {
          fail(`settings-view.no-label-caps.${id}`, sample.labelCapsCount, `section "${id}" has zero .label-caps elements`);
        }
        const badHeadings = (sample.settingsHeadings ?? []).filter(
          (h) => h.fontSize !== "13px" || h.fontWeight !== "600",
        );
        if (badHeadings.length > 0) {
          fail(
            `settings-view.heading-typography.${id}`,
            badHeadings,
            `section "${id}" SettingsHeading renders at 13px/600 (text-ui font-semibold)`,
          );
        }
        for (const hdr of sample.contentHeaderEdges ?? []) {
          if (hdr.fontSize !== "14px" || hdr.fontWeight !== "600" || hdr.borderBottomWidth !== "0px") {
            fail(
              `settings-view.unified-header.${id}.${hdr.kind}`,
              hdr,
              `${hdr.kind} uses unified 14px/600 borderless SettingsHeader`,
            );
          }
          if (hdr.deltaLeft !== null && hdr.deltaLeft > 2.5) {
            fail(
              `settings-view.content-header-left.${id}.${hdr.kind}`,
              hdr,
              `${hdr.kind} left edge aligns with column left edge (<= 2.5px)`,
            );
          }
          if (hdr.deltaRight !== null && hdr.deltaRight > 2.5) {
            fail(
              `settings-view.content-header-right.${id}.${hdr.kind}`,
              hdr,
              `${hdr.kind} right edge aligns with column right edge (<= 2.5px)`,
            );
          }
        }
      }

      // DevicePicker checks: 24px borderless ghost, desktop on its own row under PanelHeader,
      // untruncated long hostname across all 4 locales (en, zh-CN, zh-TW, ja) at 1280 and 1440.
      const dp = sections[0]?.devicePicker ?? null;
      const devicePickerMatrix = [];
      if (!dp) {
        fail("settings-view.device-picker.present", null, "multi-device fixture renders visible DevicePicker");
      } else {
        if (Math.abs(dp.height - 24) > 1 || dp.borderTopWidth !== "0px") {
          fail("settings-view.device-picker.style", dp, "24px height and borderless ghost trigger");
        }
        if (view.name === "desktop") {
          if (!dp.inPanel || dp.inHeader || !dp.belowPanelHeader) {
            fail(
              "settings-view.device-picker.placement",
              dp,
              "desktop DevicePicker sits on its own row under left PanelHeader, not in right header",
            );
          }
          if (dp.panelRight !== null && dp.right > dp.panelRight + 1) {
            fail("settings-view.device-picker.panel-overflow", dp, "DevicePicker stays inside left Panel");
          }
          if (dp.labelClientWidth === null || dp.labelClientWidth <= 160) {
            fail("settings-view.device-picker.unbounded", dp, "DevicePicker label exceeds the old 160px (max-w-40) cap");
          }
          const checkPage = await context.newPage();
          try {
            for (const vp of [
              { width: 1280, height: 900 },
              { width: 1440, height: 1000 },
            ]) {
              await checkPage.setViewportSize(vp);
              for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
                await checkPage.goto(`${base}ui-audit/index.html?fixture=settings-view&theme=${theme}&lang=${lang}`);
                await checkPage.locator('aside [data-testid="device-picker"]').first().waitFor({ state: "visible", timeout: 10_000 });
                await checkPage.evaluate(() => document.fonts.ready);
                await checkPage.waitForTimeout(80);
                const m = await checkPage.evaluate(() => {
                  const panel = document.querySelector("aside");
                  const picker = panel?.querySelector('[data-testid="device-picker"]') ?? null;
                  const label = picker?.querySelector("[data-device-label]") ?? null;
                  const panelRect = panel?.getBoundingClientRect() ?? null;
                  const pickerRect = picker?.getBoundingClientRect() ?? null;
                  return picker && label && panelRect && pickerRect
                    ? {
                        height: Math.round(pickerRect.height),
                        right: Math.round(pickerRect.right),
                        panelRight: Math.round(panelRect.right),
                        labelScrollWidth: label.scrollWidth,
                        labelClientWidth: label.clientWidth,
                        labelText: label.textContent?.trim() ?? null,
                      }
                    : null;
                });
                devicePickerMatrix.push({ width: vp.width, lang, ...m });
                if (!m || m.labelScrollWidth > m.labelClientWidth + 1 || m.right > m.panelRight + 1) {
                  fail(
                    `settings-view.device-picker.no-truncation.${vp.width}.${lang}`,
                    { width: vp.width, lang, ...m },
                    "29-char synthetic hostname is not truncated in left panel across en/zh-CN/zh-TW/ja at 1280 and 1440",
                  );
                }
              }
            }
          } finally {
            await checkPage.close();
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
        devicePickerMatrix,
        edgeSummary,
        sections,
      });
    } finally {
      await page.close();
    }
  };
}
