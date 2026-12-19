import { inspectVisualInvariants } from "../lib/invariants.mjs";

/** True when two viewport rectangles overlap by more than `tol` px on both axes. */
function rectsOverlap(a, b, tol = 0.5) {
  return a.left < b.right - tol && a.right > b.left + tol && a.top < b.bottom - tol && a.bottom > b.top + tol;
}

/**
 * Audit first-run setup cards, login / local setup pages, error boundary cards,
 * and mobile 390 elevation & non-overlap for toast and download progress.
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

      // 3. Setup Step 02: Where cards + sign-in box
      await visit("part=where");
      await checkSurface("where", {
        expectCards: ['button[data-choice]', '[data-testid="where-sign-in"]'],
        expectControls: ['[data-testid="where-retry"]'],
      });

      // 4. Setup Step 03: First session folders + prompts + custom textarea
      await visit("part=first");
      await checkSurface("first", {
        expectCards: [],
        expectControls: ['button[data-prompt]', '[data-testid="first-own"]', '[role="radiogroup"][aria-label="Run with"]'],
      });

      // 5. Login page
      await visit("part=login");
      await checkSurface("login", {
        expectControls: ["input", 'button[type="submit"]'],
      });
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

      // 6. Local setup page (with details open so form + CommandBox are both visible)
      await visit("part=local-setup");
      await page.locator('[data-testid="setup-with-code"] summary').click();
      await checkSurface("local-setup", {
        expectControls: ['[data-testid="setup-code"]', '[data-testid="setup-submit"]'],
      });

      // 7. Error boundaries & plugin notices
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

      // 8. Mobile 390 elevation & non-overlap (and desktop invariance)
      for (const show of ["toast", "downloads", "both"]) {
        await visit(`part=mobile-notices&show=${show}`);
        // Let ResizeObserver & layout effects settle.
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const geom = await page.evaluate(() => {
          const box = (el) => {
            if (!el) return null;
            const r = el.getBoundingClientRect();
            return { left: +r.left.toFixed(1), top: +r.top.toFixed(1), right: +r.right.toFixed(1), bottom: +r.bottom.toFixed(1), width: +r.width.toFixed(1), height: +r.height.toFixed(1) };
          };
          const composer = document.querySelector("[data-composer-tray]") ?? document.querySelector("[data-composer]");
          const send = document.querySelector('[data-composer] button[data-variant="primary"]');
          const nav = document.querySelector("nav.pb-safe");
          const toast = document.querySelector('[data-testid="setup-toast"]');
          const toastWrap = toast?.parentElement ?? null;
          const transfers = document.querySelector('[data-testid="blob-transfers"]');
          return {
            win: { w: window.innerWidth, h: window.innerHeight },
            composer: box(composer),
            send: box(send),
            nav: box(nav),
            toast: box(toast),
            toastBottomCss: toastWrap ? getComputedStyle(toastWrap).bottom : null,
            transfers: box(transfers),
            transfersBottomCss: transfers ? getComputedStyle(transfers).bottom : null,
            transfersRightCss: transfers ? getComputedStyle(transfers).right : null,
          };
        });
        results.push({ ...scope, part: `mobile-notices-${show}`, geom });

        if (!geom.composer || !geom.send) {
          fail(`notices-${show}.composer-found`, geom, "Composer and Send button rendered");
          continue;
        }
        if (mobile && !geom.nav) {
          fail(`notices-${show}.nav-found`, geom, "mobile bottom nav rendered");
          continue;
        }

        if (show === "toast" || show === "both") {
          if (!geom.toast) fail(`notices-${show}.toast-found`, null, "setup toast rendered");
          else {
            if (geom.toast.left < -0.5 || geom.toast.right > geom.win.w + 0.5 || geom.toast.top < -0.5 || geom.toast.bottom > geom.win.h + 0.5) {
              fail(`notices-${show}.toast-inside`, geom, "toast inside viewport");
            }
            if (mobile) {
              if (rectsOverlap(geom.toast, geom.composer) || rectsOverlap(geom.toast, geom.send)) {
                fail(`notices-${show}.toast-overlaps-composer`, { toast: geom.toast, composer: geom.composer, send: geom.send }, "toast does not cover Composer or Send");
              }
              if (geom.nav && rectsOverlap(geom.toast, geom.nav)) {
                fail(`notices-${show}.toast-overlaps-nav`, { toast: geom.toast, nav: geom.nav }, "toast does not cover mobile bottom nav");
              }
              if (geom.toast.bottom > geom.composer.top + 0.5) {
                fail(`notices-${show}.toast-above-composer`, { toastBottom: geom.toast.bottom, composerTop: geom.composer.top }, "toast bottom edge sits above Composer top edge");
              }
            } else if (geom.toastBottomCss !== "64px") {
              fail(`notices-${show}.desktop-toast-pos`, geom.toastBottomCss, "desktop toast stays at bottom-16 (64px)");
            }
          }
        }

        if (show === "downloads" || show === "both") {
          if (!geom.transfers) fail(`notices-${show}.downloads-found`, null, "blob transfers rendered");
          else {
            if (geom.transfers.left < -0.5 || geom.transfers.right > geom.win.w + 0.5 || geom.transfers.top < -0.5 || geom.transfers.bottom > geom.win.h + 0.5) {
              fail(`notices-${show}.downloads-inside`, geom, "downloads inside viewport");
            }
            if (mobile) {
              if (rectsOverlap(geom.transfers, geom.composer) || rectsOverlap(geom.transfers, geom.send)) {
                fail(`notices-${show}.downloads-overlaps-composer`, { transfers: geom.transfers, composer: geom.composer, send: geom.send }, "downloads do not cover Composer or Send");
              }
              if (geom.nav && rectsOverlap(geom.transfers, geom.nav)) {
                fail(`notices-${show}.downloads-overlaps-nav`, { transfers: geom.transfers, nav: geom.nav }, "downloads do not cover mobile bottom nav");
              }
              if (geom.transfers.bottom > geom.composer.top + 0.5) {
                fail(`notices-${show}.downloads-above-composer`, { transfersBottom: geom.transfers.bottom, composerTop: geom.composer.top }, "downloads sit above Composer");
              }
            } else if (geom.transfersBottomCss !== "12px" || geom.transfersRightCss !== "12px") {
              fail(`notices-${show}.desktop-downloads-pos`, { bottom: geom.transfersBottomCss, right: geom.transfersRightCss }, "desktop downloads stay at bottom-3 right-3 (12px)");
            }
          }
        }

        if (show === "both" && mobile && geom.toast && geom.transfers) {
          if (rectsOverlap(geom.toast, geom.transfers)) {
            fail("notices-both.overlap", { toast: geom.toast, transfers: geom.transfers }, "toast and downloads do not overlap each other on mobile");
          }
        }

        if (mobile) {
          await snap(page, { path: `${out}/setup-corners-notices-${show}-${theme}-${view.name}.png`, animations: "disabled" });
        }
      }
    } finally {
      await page.close();
    }
  };
}
