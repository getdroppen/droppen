import { inspectVisualInvariants } from "../lib/invariants.mjs";

/** True when two viewport rectangles overlap by more than `tol` px on both axes. */
function rectsOverlap(a, b, tol = 0.5) {
  return a.left < b.right - tol && a.right > b.left + tol && a.top < b.bottom - tol && a.bottom > b.top + tol;
}

/**
 * Audit first-run setup cards, login / local setup pages, first-run card,
 * error boundary cards, and mobile 390 elevation & non-overlap for toast and
 * download progress over the entire bottom dock (ActivityBar, ServerQueueList,
 * ComposerBox, and mobile nav), plus desktop non-interference at 1225/1280/1440.
 */
export function createSetupCornersCheck({ base, out, results, failures, snap }) {
  return async function auditSetupCorners(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "setup-corners", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `setup-corners.${id}`, actual, expected });
    const mobile = view.name === "mobile";

    const visit = async (params) => {
      await page.goto(`${base}ui-audit/index.html?fixture=setup-corners&${params}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root]");
    };

    const checkSurface = async (name, { expectCards = [], expectControls = [], root = "[data-fixture-root]" } = {}) => {
      const visuals = await inspectVisualInvariants(page, { rootSelector: root, fallbackBody: false });
      if (visuals.invalidRadiusShadow.length) {
        fail(`${name}.V1-V2`, visuals.invalidRadiusShadow.slice(0, 4), "corners on ladder and concentric, shadows from tokens");
      }
      if (visuals.invalidBorderW.length) {
        fail(`${name}.V3`, visuals.invalidBorderW.slice(0, 4), "1px borders (2px only on signals)");
      }
      if (visuals.invalidColor.length) {
        fail(`${name}.V4`, visuals.invalidColor.slice(0, 4), "colour only on signals");
      }

      const layout = await page.evaluate(
        ({ root, expectCards, expectControls }) => {
          const container = document.querySelector(root);
          if (!container) return { missingRoot: true };
          const wide = [container, ...container.querySelectorAll("*")]
            .filter((e) => {
              const st = getComputedStyle(e);
              const srOnly = st.position === "absolute" && e.clientWidth <= 1 && e.clientHeight <= 1;
              return (
                !srOnly &&
                e.clientWidth > 0 &&
                e.scrollWidth > e.clientWidth &&
                st.overflowX !== "visible" &&
                st.textOverflow !== "ellipsis"
              );
            })
            .map((e) => ({ tag: e.tagName, id: e.getAttribute("data-testid"), sw: e.scrollWidth, cw: e.clientWidth }));

          const checkRadii = (selectors, expectedPx) =>
            selectors.map((sel) => {
              const els = [...container.querySelectorAll(sel)].filter((e) => e.getBoundingClientRect().width > 0);
              const radii = els.map((e) => {
                const s = getComputedStyle(e);
                return [s.borderTopLeftRadius, s.borderTopRightRadius, s.borderBottomRightRadius, s.borderBottomLeftRadius];
              });
              const bad = radii.filter((r) => r.some((c) => c !== expectedPx));
              return { sel, count: els.length, bad };
            });

          const uppercaseLabels = [...container.querySelectorAll("[data-label]")]
            .filter((e) => getComputedStyle(e).textTransform === "uppercase")
            .map((e) => e.textContent?.trim().slice(0, 40));

          return {
            missingRoot: false,
            docOverflow: document.documentElement.scrollWidth > window.innerWidth,
            docWidths: { sw: document.documentElement.scrollWidth, win: window.innerWidth },
            wide,
            cards: checkRadii(expectCards, "6px"),
            controls: checkRadii(expectControls, "4px"),
            uppercaseLabels,
          };
        },
        { root, expectCards, expectControls },
      );

      results.push({ ...scope, part: name, layout });
      if (layout.missingRoot) {
        fail(`${name}.root`, null, "fixture root rendered");
        return;
      }
      if (layout.docOverflow) {
        fail(`${name}.doc-overflow`, layout.docWidths, "scrollWidth <= innerWidth");
      }
      if (layout.wide.length) {
        fail(`${name}.overflow`, layout.wide.slice(0, 4), "strict scrollWidth <= clientWidth");
      }
      if (layout.uppercaseLabels.length) {
        fail(`${name}.V6-uppercase`, layout.uppercaseLabels, "no uppercase labels");
      }
      for (const group of layout.cards) {
        if (group.count === 0) fail(`${name}.cards-found`, group.sel, "at least one matching card");
        else if (group.bad.length) fail(`${name}.card-radius`, group, "6px (rounded-md)");
      }
      for (const group of layout.controls) {
        if (group.count === 0) fail(`${name}.controls-found`, group.sel, "at least one matching control");
        else if (group.bad.length) fail(`${name}.control-radius`, group, "4px (rounded-sm)");
      }
    };

    const readNoticesGeom = () =>
      page.evaluate(() => {
        const box = (el) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { left: +r.left.toFixed(1), top: +r.top.toFixed(1), right: +r.right.toFixed(1), bottom: +r.bottom.toFixed(1), width: +r.width.toFixed(1), height: +r.height.toFixed(1) };
        };
        const dock = document.querySelector('[data-testid="composer-bottom-dock"]');
        const band = document.querySelector("[data-composer-band]");
        const firstUnreadBtn = document.querySelector("[data-first-unread]");
        const jumpBtn = document.querySelector('[data-testid="jump-to-newest"]');
        const activity = document.querySelector("[data-activity-bar]");
        const stopBtn = activity?.querySelector("button") ?? null;
        const queueBtns = [...(dock?.querySelectorAll("button") ?? [])].filter(
          (b) => !b.closest("[data-composer]") && !b.closest("[data-activity-bar]"),
        );
        const composer = document.querySelector("[data-composer-tray]") ?? document.querySelector("[data-composer]");
        const send = document.querySelector('[data-composer] button[data-variant="primary"]');
        const nav = document.querySelector("nav.pb-safe");
        const toast = document.querySelector('[data-testid="setup-toast"]');
        const toastWrap = toast?.parentElement ?? null;
        const transfers = document.querySelector('[data-testid="blob-transfers"]');
        return {
          win: { w: window.innerWidth, h: window.innerHeight },
          dock: box(dock),
          band: box(band),
          firstUnreadBtn: box(firstUnreadBtn),
          jumpBtn: box(jumpBtn),
          activity: box(activity),
          stopBtn: box(stopBtn),
          queueBtns: queueBtns.map(box).filter(Boolean),
          composer: box(composer),
          send: box(send),
          nav: box(nav),
          toast: box(toast),
          toastInlineBottom: toastWrap?.style.bottom ?? "",
          toastBottomCss: toastWrap ? getComputedStyle(toastWrap).bottom : null,
          transfers: box(transfers),
          transfersInlineBottom: transfers?.style.bottom ?? "",
          transfersBottomCss: transfers ? getComputedStyle(transfers).bottom : null,
          transfersRightCss: transfers ? getComputedStyle(transfers).right : null,
        };
      });

    try {
      // 1. Setup Step 01: tool card list
      await visit("part=tools-list");
      await checkSurface("tools-list", {
        expectCards: ["section[data-tool]", '[data-testid="tools-git"]', '[data-testid="tools-advanced"]'],
        expectControls: ['[role="status"][data-tone]', '[data-testid="install"]'],
      });
      await snap(page, { path: `${out}/setup-corners-tools-list-${theme}-${view.name}.png`, animations: "disabled" });

      // 2. Setup Step 01: expanded card (ConfirmBox + Segmented + CommandWell + TailBlock + AdvancedAccounts)
      await visit("part=tools-expanded");
      await checkSurface("tools-expanded", {
        expectCards: ["section[data-tool]", '[data-testid="confirm-box"]', '[data-testid="tools-advanced"]'],
        expectControls: [
          '[data-testid="confirm-command"]',
          '[data-testid="task-tail"]',
          '[role="radiogroup"][aria-label="How to install"]',
          '[data-testid="tools-advanced"] [role="radio"]',
        ],
      });
      await snap(page, { path: `${out}/setup-corners-tools-expanded-${theme}-${view.name}.png`, animations: "disabled" });

      // 3. Setup Step 01: embedded TaskTerminal + expanded AdvancedAccounts
      await visit("part=tools-terminal");
      await checkSurface("tools-terminal", {
        expectCards: ["section[data-tool]", "[data-setup-terminal]", '[data-testid="tools-advanced"]'],
        expectControls: ['[data-testid="task-stop"]', '[data-testid="tools-advanced"] [role="radio"]'],
      });
      const termPalette = await page.evaluate(() => {
        const outer = document.querySelector("[data-setup-terminal]");
        if (!outer) return null;
        const st = getComputedStyle(outer);
        return { bg: st.backgroundColor, border: st.borderTopColor };
      });
      if (!termPalette || termPalette.bg !== "rgb(15, 17, 21)" || termPalette.border !== "rgb(43, 49, 58)") {
        fail("tools-terminal.palette", termPalette, "TaskTerminal uses xterm-pane palette (#0f1115 / #2b313a)");
      }

      // 4. Setup Step 02: Where cards + sign-in box
      await visit("part=where");
      await checkSurface("where", {
        expectCards: ["button[data-choice]", '[data-testid="where-sign-in"]'],
        expectControls: ['[data-testid="where-retry"]'],
      });

      // 5. Setup Step 03: First session folders + prompts + custom textarea
      await visit("part=first");
      await checkSurface("first", {
        expectCards: [],
        expectControls: ["button[data-prompt]", '[data-testid="first-own"]', '[role="radiogroup"][aria-label="Run with"]'],
      });
      const firstOwnAuto = await page.evaluate(() => {
        const ta = document.querySelector('[data-testid="first-own"]');
        if (!ta) return null;
        const st = getComputedStyle(ta);
        return { active: document.activeElement === ta, outlineStyle: st.outlineStyle, outlineWidth: st.outlineWidth };
      });
      if (!firstOwnAuto || !firstOwnAuto.active || firstOwnAuto.outlineStyle !== "none") {
        fail("first.own-autofocus-no-double-ring", firstOwnAuto, "autoFocus on first-own shows 1px border without outer ring");
      }
      await page.keyboard.press("Shift+Tab");
      await page.keyboard.press("Tab");
      const firstOwnTab = await page.evaluate(() => {
        const ta = document.querySelector('[data-testid="first-own"]');
        if (!ta) return null;
        const st = getComputedStyle(ta);
        return { active: document.activeElement === ta, outlineStyle: st.outlineStyle, outlineWidth: st.outlineWidth };
      });
      if (!firstOwnTab || !firstOwnTab.active || firstOwnTab.outlineStyle === "none" || parseFloat(firstOwnTab.outlineWidth) < 2) {
        fail("first.own-tab-focus-ring", firstOwnTab, "2px :focus-visible ring when tabbing into first-own");
      }

      // 6. Setup Step 04: Wrap step
      await visit("part=wrap");
      await checkSurface("wrap", {
        expectCards: [],
        expectControls: ['[data-testid="step-action"]'],
      });

      // 7. First-run onboarding card
      await visit("part=first-run");
      await checkSurface("first-run", {
        expectCards: ['[data-testid="droppen-first-run"]'],
        expectControls: ['[data-testid="droppen-first-run-sign-in"]'],
      });

      // 8. Login page (autoFocus / mouse focus has single 1px border; Tab restores 2px focus ring)
      await visit("part=login");
      await checkSurface("login", {
        expectControls: ["input", 'button[type="submit"]'],
      });
      const loginFocus = await page.evaluate(() => {
        const input = document.querySelector("input");
        if (!input) return null;
        const st = getComputedStyle(input);
        return { active: document.activeElement === input, outlineStyle: st.outlineStyle, outlineWidth: st.outlineWidth };
      });
      if (!loginFocus || loginFocus.outlineStyle !== "none") {
        fail("login.autofocus-no-double-ring", loginFocus, "no outer focus ring on initial autoFocus (1px border only)");
      }
      // Keyboard Tab moves to password input and restores the 2px ink focus ring.
      await page.keyboard.press("Tab");
      const tabFocus = await page.evaluate(() => {
        const el = document.activeElement;
        if (!el || el.tagName !== "INPUT") return null;
        const st = getComputedStyle(el);
        const probe = document.body.appendChild(document.createElement("span"));
        probe.style.color = "var(--color-fg)";
        const fg = getComputedStyle(probe).color;
        probe.remove();
        return {
          type: el.getAttribute("type"),
          outlineStyle: st.outlineStyle,
          outlineWidth: st.outlineWidth,
          outlineColor: st.outlineColor,
          fg,
        };
      });
      if (!tabFocus || tabFocus.outlineStyle === "none" || parseFloat(tabFocus.outlineWidth) < 2 || tabFocus.outlineColor !== tabFocus.fg) {
        fail("login.tab-focus-ring", tabFocus, "2px ink :focus-visible ring when tabbing into input");
      }
      if (mobile) {
        const touch = await page.evaluate(() => {
          const inputs = [...document.querySelectorAll("input")].map((e) => Math.round(e.getBoundingClientRect().height));
          const submit = document.querySelector('button[type="submit"]')?.getBoundingClientRect().height ?? 0;
          return { inputs, submit: Math.round(submit) };
        });
        if (touch.inputs.length !== 2 || touch.inputs.some((h) => h < 40)) {
          fail("login.mobile-input-height", touch, "40px inputs on mobile");
        }
        if (touch.submit < 40) {
          fail("login.mobile-submit-height", touch, "40px submit button on mobile");
        }
      }
      await snap(page, { path: `${out}/setup-corners-login-${theme}-${view.name}.png`, animations: "disabled" });

      // 9. Local setup page (with details open so form + CommandBox are both visible)
      await visit("part=local-setup");
      await page.locator('[data-testid="setup-with-code"] summary').click();
      await checkSurface("local-setup", {
        expectControls: ['[data-testid="setup-code"]', '[data-testid="setup-submit"]'],
      });

      // 10. Error boundaries & plugin notices
      await visit("part=errors");
      await checkSurface("errors", {
        expectCards: [
          '[data-error-sample="route"] [role="alert"] > div',
          '[data-stale-chunk] [data-signal="warn"]',
          '[data-chunk-error] [data-signal="failed"]',
          '[data-pane-failed] [data-signal="failed"]',
          '[data-error-sample="reload-notice"] [role="alert"]',
        ],
        expectControls: [
          '[data-error-sample="route"] button',
          '[data-stale-chunk] button',
          '[data-chunk-error] button',
          '[data-pane-failed] button',
          '[data-error-sample="plugin"] button',
          '[data-error-sample="reload-notice"] [role="alert"] button',
        ],
      });
      await snap(page, { path: `${out}/setup-corners-errors-${theme}-${view.name}.png`, animations: "disabled" });

      // 11. Elevation over full bottom dock (ActivityBar + ServerQueue + Composer + Nav on mobile) on both mobile and desktop
      for (const show of ["toast", "downloads", "both"]) {
        await visit(`part=mobile-notices&show=${show}`);
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const geom = await readNoticesGeom();
        results.push({ ...scope, part: `mobile-notices-${show}`, geom });

        if (!geom.dock || !geom.band || !geom.firstUnreadBtn || !geom.jumpBtn || !geom.activity || !geom.composer || !geom.send || geom.queueBtns.length === 0) {
          fail(`notices-${show}.dock-found`, geom, "bottom dock with jump control strip, ActivityBar, ServerQueue buttons, Composer and Send rendered");
          continue;
        }
        if (mobile && !geom.nav) {
          fail(`notices-${show}.nav-found`, geom, "mobile bottom nav rendered");
          continue;
        }

        const checkClearsDock = (label, rect, g = geom) => {
          if (rect.left < -0.5 || rect.right > g.win.w + 0.5 || rect.top < -0.5 || rect.bottom > g.win.h + 0.5) {
            fail(`${label}.inside`, { rect, win: g.win }, "strictly inside viewport");
          }
          if (rectsOverlap(rect, g.dock) || rectsOverlap(rect, g.activity) || rectsOverlap(rect, g.composer) || rectsOverlap(rect, g.send)) {
            fail(`${label}.overlaps-dock`, { rect, dock: g.dock, activity: g.activity, composer: g.composer }, "does not overlap full bottom dock (ActivityBar, ServerQueue, Composer)");
          }
          if (g.band && (rectsOverlap(rect, g.band) || rect.bottom > g.band.top + 0.5)) {
            fail(`${label}.above-band`, { rect, band: g.band }, "sits above the jump/unread control strip above the composer");
          }
          if (g.firstUnreadBtn && rectsOverlap(rect, g.firstUnreadBtn)) {
            fail(`${label}.overlaps-first-unread`, { rect, firstUnreadBtn: g.firstUnreadBtn }, "does not overlap first-unread button");
          }
          if (g.jumpBtn && rectsOverlap(rect, g.jumpBtn)) {
            fail(`${label}.overlaps-jump`, { rect, jumpBtn: g.jumpBtn }, "does not overlap jump-to-newest button");
          }
          if (g.stopBtn && rectsOverlap(rect, g.stopBtn)) {
            fail(`${label}.overlaps-stop`, { rect, stopBtn: g.stopBtn }, "does not overlap ActivityBar Stop button");
          }
          for (const qb of g.queueBtns) {
            if (rectsOverlap(rect, qb)) {
              fail(`${label}.overlaps-queue-btn`, { rect, qb }, "does not overlap ServerQueue action buttons");
              break;
            }
          }
          if (mobile && g.nav && rectsOverlap(rect, g.nav)) {
            fail(`${label}.overlaps-nav`, { rect, nav: g.nav }, "does not overlap mobile bottom nav");
          }
          if (rect.bottom > g.dock.top + 0.5) {
            fail(`${label}.above-dock`, { rectBottom: rect.bottom, dockTop: g.dock.top }, "sits above the entire bottom dock");
          }
        };

        if (show === "toast" || show === "both") {
          if (!geom.toast) fail(`notices-${show}.toast-found`, null, "setup toast rendered");
          else checkClearsDock(`notices-${show}.toast`, geom.toast);
        }

        if (show === "downloads" || show === "both") {
          if (!geom.transfers) fail(`notices-${show}.downloads-found`, null, "blob transfers rendered");
          else checkClearsDock(`notices-${show}.downloads`, geom.transfers);
        }

        if (show === "both" && geom.toast && geom.transfers) {
          if (rectsOverlap(geom.toast, geom.transfers)) {
            fail("notices-both.overlap", { toast: geom.toast, transfers: geom.transfers }, "toast and downloads do not overlap");
          }
          if (geom.transfers.bottom > geom.toast.top + 0.5) {
            fail("notices-both.stack-order", { toastTop: geom.toast.top, transfersBottom: geom.transfers.bottom }, "downloads stack above toast");
          }
        }

        await snap(page, { path: `${out}/setup-corners-notices-${show}-${theme}-${view.name}.png`, animations: "disabled" });
      }

      // 12. Desktop elevation at 1225px & 1280px (above composer, stacked, dismiss fallback) + non-composer page invariance
      if (!mobile) {
        await visit("part=mobile-notices&show=both");
        for (const width of [1225, 1280]) {
          await page.setViewportSize({ width, height: 860 });
          await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
          const g = await readNoticesGeom();
          if (!g.dock || !g.band || !g.toast || !g.transfers) {
            fail(`desktop-${width}.mounted`, g, "dock, control strip, toast and downloads rendered");
            continue;
          }
          if (g.toast.bottom > g.band.top + 0.5 || rectsOverlap(g.toast, g.band) || rectsOverlap(g.toast, g.dock)) {
            fail(`desktop-${width}.toast-above-band`, { toast: g.toast, band: g.band, dock: g.dock }, "desktop toast sits above composer control strip and dock");
          }
          if (g.transfers.bottom > g.band.top + 0.5 || rectsOverlap(g.transfers, g.band) || rectsOverlap(g.transfers, g.dock)) {
            fail(`desktop-${width}.downloads-above-band`, { transfers: g.transfers, band: g.band, dock: g.dock }, "desktop downloads sit above composer control strip and dock");
          }
          if (g.transfers.bottom > g.toast.top + 0.5 || rectsOverlap(g.toast, g.transfers)) {
            fail(`desktop-${width}.stack-above-toast`, { toast: g.toast, transfers: g.transfers }, "desktop downloads stack above toast");
          }
        }
        // Dismiss toast at 1225px -> downloads drop back down right above the control strip & composer dock.
        await page.setViewportSize({ width: 1225, height: 860 });
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const beforeDismiss = await readNoticesGeom();
        await page.locator('[data-testid="setup-toast"] button').click();
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const afterDismiss = await readNoticesGeom();
        if (afterDismiss.toast !== null) {
          fail("desktop-dismiss.toast-gone", afterDismiss.toast, "toast dismissed on desktop");
        } else if (!afterDismiss.transfers || !afterDismiss.dock || !afterDismiss.band || !beforeDismiss.transfers) {
          fail("desktop-dismiss.downloads-stay", afterDismiss, "downloads stay visible on desktop");
        } else if (afterDismiss.transfers.bottom <= beforeDismiss.transfers.bottom + 10) {
          fail("desktop-dismiss.fallback", { beforeBottom: beforeDismiss.transfers.bottom, afterBottom: afterDismiss.transfers.bottom }, "desktop downloads drop back down after toast closes");
        } else if (
          afterDismiss.transfers.bottom > afterDismiss.band.top + 0.5 ||
          rectsOverlap(afterDismiss.transfers, afterDismiss.band) ||
          rectsOverlap(afterDismiss.transfers, afterDismiss.dock)
        ) {
          fail("desktop-dismiss.clears-band", afterDismiss, "desktop downloads still clear control strip and composer dock after falling back");
        }

        // Pages without a composer keep static desktop positions (toast bottom-16 / 64px, downloads bottom-3 right-3 / 12px).
        await visit("part=mobile-notices&show=both&dock=0");
        for (const width of [1225, 1440]) {
          await page.setViewportSize({ width, height: 860 });
          await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
          const g = await readNoticesGeom();
          if (g.dock !== null) {
            fail(`desktop-no-composer-${width}.no-dock`, g.dock, "no composer dock rendered");
          }
          if (g.toastInlineBottom !== "" || g.toastBottomCss !== "64px") {
            fail(`desktop-no-composer-${width}.toast-pos`, { inline: g.toastInlineBottom, css: g.toastBottomCss }, "non-composer desktop toast stays at bottom-16 (64px) with no inline override");
          }
          if (g.transfersInlineBottom !== "" || g.transfersBottomCss !== "12px" || g.transfersRightCss !== "12px") {
            fail(`desktop-no-composer-${width}.downloads-pos`, { inline: g.transfersInlineBottom, bottom: g.transfersBottomCss, right: g.transfersRightCss }, "non-composer desktop downloads stay at bottom-3 right-3 (12px) with no inline override");
          }
        }
        await page.setViewportSize({ width: view.width, height: view.height });
      }

      // 13. Mobile dynamic height: multiline Composer + ActivityBar + ServerQueue + 4 downloads + long toast + dismiss fallback + soft keyboard shrink
      if (mobile) {
        await visit("part=mobile-notices&show=dynamic");
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const before = await readNoticesGeom();
        if (!before.dock || !before.band || !before.toast || !before.transfers) {
          fail("dynamic.mounted", before, "dock, control strip, long toast and 4 downloads mounted");
        } else {
          if (before.transfers.top < -0.5 || before.toast.top < -0.5) {
            fail("dynamic.inside-top", { toast: before.toast, transfers: before.transfers }, "never clipped off top of viewport");
          }
          if (
            before.toast.bottom > before.band.top + 0.5 ||
            before.transfers.bottom > before.band.top + 0.5 ||
            rectsOverlap(before.toast, before.band) ||
            rectsOverlap(before.transfers, before.band) ||
            rectsOverlap(before.toast, before.dock) ||
            rectsOverlap(before.transfers, before.dock) ||
            rectsOverlap(before.toast, before.transfers)
          ) {
            fail("dynamic.no-overlap", before, "no overlap between long toast, 4 downloads, control strip, and tall bottom dock");
          }
          // Soft keyboard viewport shrink (844 -> 580 realistic keyboard, and 520 extreme)
          for (const kbHeight of [580, 520]) {
            await page.setViewportSize({ width: 390, height: kbHeight });
            await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
            const kb = await readNoticesGeom();
            if (!kb.toast || !kb.transfers || !kb.dock || !kb.band) {
              fail(`dynamic-kb-${kbHeight}.mounted`, kb, "dock, control strip, toast and downloads remain mounted under keyboard");
            } else if (
              kb.transfers.top < -0.5 ||
              kb.toast.top < -0.5 ||
              kb.toast.bottom > kb.band.top + 0.5 ||
              rectsOverlap(kb.toast, kb.transfers) ||
              rectsOverlap(kb.toast, kb.band) ||
              rectsOverlap(kb.transfers, kb.band) ||
              rectsOverlap(kb.toast, kb.dock) ||
              rectsOverlap(kb.transfers, kb.dock)
            ) {
              fail(`dynamic-kb-${kbHeight}.bounds`, kb, `clamped inside ${kbHeight}px viewport with zero overlap`);
            }
          }
          // Restore 844px and dismiss toast -> downloads drop back down right above control strip & dock
          await page.setViewportSize({ width: view.width, height: view.height });
          await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
          await page.locator('[data-testid="setup-toast"] button').click();
          await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
          const afterDismiss = await readNoticesGeom();
          if (afterDismiss.toast !== null) {
            fail("dynamic-dismiss.toast-gone", afterDismiss.toast, "toast dismissed");
          } else if (!afterDismiss.transfers || !afterDismiss.dock || !afterDismiss.band) {
            fail("dynamic-dismiss.downloads-stay", afterDismiss, "downloads stay visible");
          } else if (afterDismiss.transfers.bottom <= before.transfers.bottom + 10) {
            fail("dynamic-dismiss.fallback", { beforeBottom: before.transfers.bottom, afterBottom: afterDismiss.transfers.bottom }, "downloads drop back down after toast closes");
          } else if (
            rectsOverlap(afterDismiss.transfers, afterDismiss.band) ||
            afterDismiss.transfers.bottom > afterDismiss.band.top + 0.5 ||
            rectsOverlap(afterDismiss.transfers, afterDismiss.dock) ||
            afterDismiss.transfers.bottom > afterDismiss.dock.top + 0.5
          ) {
            fail("dynamic-dismiss.clears-dock", afterDismiss, "downloads still clear control strip and full bottom dock after falling back");
          }
        }
      }
    } finally {
      await page.close();
    }
  };
}
