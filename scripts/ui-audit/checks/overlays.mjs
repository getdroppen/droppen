import { elevationTokens, inspectVisualInvariants, RULES } from "../lib/invariants.mjs";

/**
 * One open floating layer, in the page: its box, its four corners, its
 * surface (fill, line, elevation) beside the tokens' (`pop`, `border-pop`),
 * the viewport, and whether it or anything in it that clips is wider than
 * its box (`scrollWidth > clientWidth`, strictly; a line cut short with an
 * ellipsis on purpose is not). `rows` are its rows (a selector
 * inside it): each one's box, corners, left padding and fill.
 */
function layerFacts({ sel, rows }) {
  const found = [...document.querySelectorAll(sel)].filter((e) => e.getBoundingClientRect().width > 0);
  if (found.length !== 1) return { count: found.length };
  const layer = found[0];
  const probe = document.body.appendChild(document.createElement("span"));
  const token = (prop, value) => {
    probe.style[prop] = value;
    const out = getComputedStyle(probe)[prop];
    probe.style[prop] = "";
    return out;
  };
  const tokens = {
    pop: token("backgroundColor", "var(--color-pop)"),
    borderPop: token("color", "var(--color-border-pop)"),
    hover: token("backgroundColor", "var(--color-hover)"),
    selected: token("backgroundColor", "var(--color-selected)"),
    fg: token("color", "var(--color-fg)"),
  };
  probe.remove();
  const box = (e) => {
    const r = e.getBoundingClientRect();
    return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
  };
  const corners = (st) => [st.borderTopLeftRadius, st.borderTopRightRadius, st.borderBottomRightRadius, st.borderBottomLeftRadius];
  const st = getComputedStyle(layer);
  const wide = [layer, ...layer.querySelectorAll("*")]
    .filter((e) => {
      const es = getComputedStyle(e);
      return e.clientWidth > 0 && e.scrollWidth > e.clientWidth && es.overflowX !== "visible" && es.textOverflow !== "ellipsis";
    })
    .map((e) => e.outerHTML.slice(0, 90));
  return {
    count: 1,
    box: box(layer),
    corners: corners(st),
    bg: st.backgroundColor,
    border: { width: st.borderTopWidth, color: st.borderTopColor },
    shadow: st.boxShadow,
    padding: st.paddingLeft,
    tokens,
    wide,
    window: { width: innerWidth, height: innerHeight },
    rows: rows
      ? [...layer.querySelectorAll(rows)].map((r) => {
          const rs = getComputedStyle(r);
          return { box: box(r), corners: corners(rs), padding: rs.paddingLeft, bg: rs.backgroundColor, lines: r.querySelectorAll("span").length, text: r.textContent.trim().slice(0, 40) };
        })
      : [],
  };
}

/**
 * Where the focused element's 2px ring is drawn, and the box of every
 * ancestor that clips it: the ring must lie inside each one. `ends` also
 * holds the top and bottom to it (an element at the start of a layer, where
 * no scrolling brings the ring into view).
 */
function focusRing(ends = false) {
  const el = document.activeElement;
  if (!el || el === document.body) return null;
  const st = getComputedStyle(el);
  const r = el.getBoundingClientRect();
  const out = (parseFloat(st.outlineOffset) || 0) + (parseFloat(st.outlineWidth) || 0);
  const ring = { left: r.left - out, top: r.top - out, right: r.right + out, bottom: r.bottom + out };
  const clipped = [];
  for (let a = el.parentElement; a; a = a.parentElement) {
    const as = getComputedStyle(a);
    if (as.overflowX === "visible" && as.overflowY === "visible") continue;
    const b = a.getBoundingClientRect();
    const bl = parseFloat(as.borderLeftWidth) || 0;
    const bt = parseFloat(as.borderTopWidth) || 0;
    const inner = { left: b.left + bl, top: b.top + bt, right: b.left + bl + a.clientWidth, bottom: b.top + bt + a.clientHeight };
    // A scroller clips only across its scrolling axis' ends when they are in view; its sides always.
    const sideOut = ring.left < inner.left - 0.5 || ring.right > inner.right + 0.5;
    const endOut = ends && (ring.top < inner.top - 0.5 || ring.bottom > inner.bottom + 0.5);
    if (sideOut || endOut) clipped.push({ tag: a.tagName, inner, ring });
  }
  return {
    visible: st.outlineStyle !== "none" && (parseFloat(st.outlineWidth) || 0) >= 2,
    box: ring,
    width: st.outlineWidth,
    color: st.outlineColor,
    clipped,
    text: (el.textContent ?? "").trim().slice(0, 40),
  };
}

/**
 * The app's floating layers open (`?fixture=overlays&part=`), each held to
 * docs/ui-spec.md §2: the `pop` surface, a 1px `border-pop` line, 6px
 * corners and the popover elevation; menu rows 2px in from the layer's edge
 * on both axes with 4px corners (6 = 4 + 2), 32px (44px under a finger) with
 * 11px inside; V1–V4 over each layer with a row highlighted at either end;
 * the layer inside the viewport and nothing in it wider than its box. The
 * input list's and the search's rows show the reader's row in `selected` and
 * the pointer's in `hover`, with a keyboard ring the scroller does not cut.
 * The shared dialog's × is 20px, 36px under a finger, its keyboard ring
 * inside the dialog's top edge; the guide's toast, the download list and a
 * screen's sync notices float on the same surface (the toast in ink). The
 * cloud bar's device switch has menu rows, its "set as main device" row
 * last with its lower corners. Under a finger, on a phone and at a tablet's
 * width, a running session's header still shows its title beside the status
 * and the four 36px buttons inside its first row (each keyboard ring on its
 * own button), and that row is not wider than the screen.
 */
export function createOverlaysCheck({ base, out, results, failures, snap, browser }) {
  return async function auditOverlays(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "overlays", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `overlays.${id}`, actual, expected });
    const coarse = view.name === "mobile";
    const rowHeight = coarse ? 44 : 32;
    const near = (a, b, tol = 0.6) => Math.abs(a - b) <= tol;
    const tokens = await (async () => {
      await page.goto(`${base}ui-audit/index.html?fixture=overlays&part=dialog&theme=${theme}`);
      return elevationTokens(page);
    })();
    const popover = tokens[1];

    const visit = async (part) => {
      await page.goto(`${base}ui-audit/index.html?fixture=overlays&part=${part}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root]");
    };
    const settled = (sel) =>
      page.waitForFunction(
        (s) => {
          const el = [...document.querySelectorAll(s)].find((e) => e.getBoundingClientRect().width > 0);
          return el && getComputedStyle(el).opacity === "1" && !el.hasAttribute("data-starting-style");
        },
        sel,
        { timeout: 5_000 },
      );
    const shot = (name) => snap(page, { path: `${out}/overlays-${name}-${theme}-${view.name}.png`, animations: "disabled" });

    /**
     * The surface checks on the one open layer `sel`; `corners` are the
     * radii it should draw (6 all round unless a sheet). `shell`: V3 and V4
     * on the layer itself only, for a sheet that carries a page's own
     * content. Returns its facts.
     */
    const surface = async (name, sel, { rows = null, corners = ["6px", "6px", "6px", "6px"], ink = false, shell = false } = {}) => {
      await settled(sel);
      const f = await page.evaluate(layerFacts, { sel, rows });
      results.push({ ...scope, layer: name, ...f });
      if (f.count !== 1) {
        fail(`${name}.open`, f.count, "exactly one open layer");
        return null;
      }
      if (f.corners.join(" ") !== corners.join(" ")) fail(`${name}.corners`, f.corners, corners.join(" "));
      if (!ink) {
        if (f.bg !== f.tokens.pop) fail(`${name}.surface`, f.bg, `pop (${f.tokens.pop})`);
        if (f.border.width !== "1px" || f.border.color !== f.tokens.borderPop) fail(`${name}.line`, f.border, `1px border-pop (${f.tokens.borderPop})`);
      }
      if (RULES.elevation(f.shadow) !== popover) fail(`${name}.elevation`, f.shadow, "the popover elevation");
      const { box: b, window: w } = f;
      if (b.left < -0.5 || b.right > w.width + 0.5 || b.top < -0.5 || b.bottom > w.height + 0.5) fail(`${name}.inside`, { box: b, window: w }, "inside the viewport");
      if (f.wide.length) fail(`${name}.overflow`, f.wide.slice(0, 3), "nothing wider than its box (scrollWidth > clientWidth)");
      const visuals = await inspectVisualInvariants(page, { rootSelector: sel, fallbackBody: false });
      if (visuals.invalidRadiusShadow.length) fail(`${name}.V1-V2`, visuals.invalidRadiusShadow.slice(0, 3), "corners on the ladder and concentric, shadows from the tokens");
      if (shell) {
        if (f.border.width !== "1px") fail(`${name}.V3`, f.border, "a 1px line");
      } else {
        if (visuals.invalidBorderW.length) fail(`${name}.V3`, visuals.invalidBorderW.slice(0, 3), "1px rules");
        if (visuals.invalidColor.length) fail(`${name}.V4`, visuals.invalidColor.slice(0, 3), "colour only on signals");
      }
      return f;
    };

    /** A menu's rows: 2px in on both axes, 4px corners, 11px inside, `rowHeight` (taller only with a second line). */
    const menuRows = async (name, sel, rowSel) => {
      const f = await surface(name, sel, { rows: rowSel });
      if (!f) return;
      if (f.rows.length === 0) {
        fail(`${name}.rows`, 0, "rows in the open menu");
        return;
      }
      const { box: b } = f;
      for (const r of f.rows) {
        const inset = [r.box.left - b.left, b.right - r.box.right];
        if (!inset.every((d) => near(d, 2))) fail(`${name}.row-inset`, { row: r.text, inset }, "2px from the layer's edge (1px line + 1px padding)");
        if (r.corners.some((c) => c !== "4px")) fail(`${name}.row-corners`, { row: r.text, corners: r.corners }, "4px (6 − 2)");
        if (r.padding !== "11px") fail(`${name}.row-padding`, { row: r.text, padding: r.padding }, "11px inside");
        const twoLine = r.lines > 1;
        if (twoLine ? r.box.height < rowHeight - 0.5 : !near(r.box.height, rowHeight)) fail(`${name}.row-height`, { row: r.text, height: r.box.height }, `${rowHeight}px`);
      }
      const first = f.rows[0];
      const last = f.rows[f.rows.length - 1];
      if (!near(first.box.top - b.top, 2) || !near(b.bottom - last.box.bottom, 2)) fail(`${name}.row-ends`, { top: first.box.top - b.top, bottom: b.bottom - last.box.bottom }, "first and last rows 2px from the layer's edge");
      // Each end's row highlighted, for V1 at the layer's corners.
      for (const at of [0, f.rows.length - 1]) {
        await page.locator(`${sel} ${rowSel}`).nth(at).hover();
        const visuals = await inspectVisualInvariants(page, { rootSelector: sel, fallbackBody: false });
        if (visuals.invalidRadiusShadow.length) fail(`${name}.highlight-V1`, { row: at, found: visuals.invalidRadiusShadow.slice(0, 3) }, "the highlighted row concentric with the layer");
      }
    };

    const closeAll = async (sel) => {
      await page.keyboard.press("Escape");
      await page.waitForFunction((s) => ![...document.querySelectorAll(s)].some((e) => e.getBoundingClientRect().width > 0), sel, { timeout: 5_000 });
    };

    /** A list layer's rows: the reader's in `selected`, the pointer's in `hover`, a keyboard ring nothing cuts. */
    const listRows = async (name, sel, rowSel, current) => {
      const facts = await page.evaluate(
        ({ sel, rowSel, current }) => {
          const layer = [...document.querySelectorAll(sel)].find((e) => e.getBoundingClientRect().width > 0);
          const rows = layer ? [...layer.querySelectorAll(rowSel)] : [];
          const cur = layer?.querySelector(current);
          return { rows: rows.length, current: cur ? getComputedStyle(cur).backgroundColor : null };
        },
        { sel, rowSel, current },
      );
      const f = await page.evaluate(layerFacts, { sel, rows: null });
      if (facts.rows === 0) {
        fail(`${name}.rows`, 0, "rows in the open list");
        return;
      }
      if (facts.current !== f.tokens.selected) fail(`${name}.current`, facts.current, `selected (${f.tokens.selected})`);
      if (!coarse) {
        const other = page.locator(`${sel} ${rowSel}:not(${current})`).first();
        await other.hover();
        const bg = await other.evaluate((e) => getComputedStyle(e).backgroundColor);
        if (bg !== f.tokens.hover) fail(`${name}.hover`, bg, `hover (${f.tokens.hover})`);
      }
      // Keyboard focus on a row: the ring is drawn, ink, and nothing clips it.
      await page.locator(`${sel} ${rowSel}`).nth(1).focus();
      await page.keyboard.press("Shift+Tab");
      await page.keyboard.press("Tab");
      const ring = await page.evaluate(focusRing);
      if (!ring || !ring.visible || ring.color !== f.tokens.fg) fail(`${name}.focus-ring`, ring, "a 2px ink ring on the focused row");
      else if (ring.clipped.length) fail(`${name}.focus-ring-clipped`, ring.clipped.slice(0, 2), "the ring inside every box that clips it");
      await shot(`${name}-focus`);
    };

    try {
      // Menus.
      await visit("menus");
      await page.locator('[data-overlay-host="session-menu"] button').click();
      await menuRows("session-menu", '[role="menu"]', '[role="menuitem"]');
      await shot("session-menu");
      await closeAll('[role="menu"]');

      await page.locator('[data-testid="actions-fixture-device"]').click();
      await menuRows("row-menu", '[data-testid="actions-menu-fixture-device"]', '[role="menuitem"]');
      await shot("row-menu");
      await closeAll('[role="menu"]');

      await page.locator('[data-overlay-host="context-menu"]').click({ button: "right" });
      await menuRows("context-menu", '[role="menu"]', '[role="menuitem"]');
      await shot("context-menu");
      await closeAll('[role="menu"]');

      await page.locator('[data-overlay-host="more-menu"] button[aria-haspopup]').click();
      await menuRows("more-menu", '[role="menu"]', '[role="menuitem"]');
      await shot("more-menu");
      await closeAll('[role="menu"]');

      // The cloud bar's device switch: menu rows, and "set as main device" last, its lower corners the layer's less 2.
      await visit("switcher");
      await page.locator('[data-testid="machine-switcher"]').click();
      const switcher = '[role="dialog"]:has([data-testid="machine-switcher-list"])';
      const deviceRows = '[data-testid="machine-switcher-list"] button';
      const sw = await surface("switcher", switcher, { rows: `${deviceRows}, [data-testid="set-main-device"]` });
      if (sw) {
        const devices = sw.rows.slice(0, -1);
        const footer = sw.rows[sw.rows.length - 1];
        if (devices.length === 0 || footer?.text !== "set as main device") fail("switcher.rows", sw.rows.map((r) => r.text), "the devices, then set as main device");
        else {
          for (const r of sw.rows) {
            const inset = [r.box.left - sw.box.left, sw.box.right - r.box.right];
            if (!inset.every((d) => near(d, 2))) fail("switcher.row-inset", { row: r.text, inset }, "2px from the layer's edge (1px line + 1px padding)");
            if (r.padding !== "11px") fail("switcher.row-padding", { row: r.text, padding: r.padding }, "11px inside");
            if (!near(r.box.height, rowHeight)) fail("switcher.row-height", { row: r.text, height: r.box.height }, `${rowHeight}px`);
          }
          for (const r of devices) if (r.corners.some((c) => c !== "4px")) fail("switcher.row-corners", { row: r.text, corners: r.corners }, "4px (6 − 2)");
          if (footer.corners[2] !== "4px" || footer.corners[3] !== "4px") fail("switcher.footer-corners", footer.corners, "4px lower corners (6 − 2)");
          if (!near(devices[0].box.top - sw.box.top, 2) || !near(sw.box.bottom - footer.box.bottom, 2)) {
            fail("switcher.row-ends", { top: devices[0].box.top - sw.box.top, bottom: sw.box.bottom - footer.box.bottom }, "first and last rows 2px from the layer's edge");
          }
          for (const row of [page.locator(`${switcher} ${deviceRows}`).first(), page.locator(`${switcher} [data-testid="set-main-device"]`)]) {
            await row.hover();
            const visuals = await inspectVisualInvariants(page, { rootSelector: switcher, fallbackBody: false });
            if (visuals.invalidRadiusShadow.length) fail("switcher.highlight-V1", visuals.invalidRadiusShadow.slice(0, 3), "the highlighted row concentric with the layer");
          }
        }
      }
      await shot("switcher");

      // The input list: the rail's card and list on a desktop, the header's sheet under a finger.
      await visit("inputs");
      if (coarse) {
        await page.locator("[data-input-list-button]").click();
        await surface("input-sheet", "[data-bottom-sheet]", { corners: ["6px", "6px", "0px", "0px"] });
        await listRows("input-sheet", "[data-bottom-sheet]", "[data-input-row]", "[data-input-row][aria-current]");
        await shot("input-sheet");
      } else {
        await page.locator("[data-input-dot][aria-current]").hover();
        await surface("input-card", "[data-input-card]");
        await shot("input-card");
        await page.mouse.move(0, 0);
        await page.locator("[data-input-rail-list]").click();
        const list = '[role="dialog"]:has([data-input-list])';
        await surface("input-list", list);
        await listRows("input-list", list, "[data-input-row]", "[data-input-row][aria-current]");
        await shot("input-list");
        await closeAll(list);
        await page.locator("[data-input-list-button]").click();
        await surface("input-list-header", list);
        await closeAll(list);
      }

      // The search's matches.
      await visit("search");
      await page.locator('[data-overlay-host="search"] button[aria-expanded]').click();
      const matches = '[data-overlay-host="search"] [role="listbox"]';
      await surface("search-matches", matches);
      const mf = await page.evaluate(layerFacts, { sel: matches, rows: "li > button" });
      if (!mf.rows?.length) fail("search-matches.rows", 0, "rows in the open list");
      for (const r of mf.rows ?? []) {
        const inset = [r.box.left - mf.box.left, mf.box.right - r.box.right];
        if (!inset.every((d) => near(d, 2)) || r.corners.some((c) => c !== "4px")) fail("search-matches.row", { row: r.text, inset, corners: r.corners }, "2px in, 4px corners");
      }
      await listRows("search-matches", matches, "li > button", '[aria-selected="true"] > button');
      await shot("search-matches");

      // The shared dialog's ×: 20px, 36px under a finger.
      await visit("dialog");
      await surface("dialog", '[role="dialog"]');
      const close = await page.locator('[role="dialog"] button[aria-label]').first().boundingBox();
      const want = coarse ? 36 : 20;
      if (!close || !near(close.width, want) || !near(close.height, want)) fail("dialog.close", close, `a ${want}px ×`);
      // The ×'s keyboard ring: it sits at the dialog's top edge, which clips.
      const closeSel = '[role="dialog"] button[aria-label]';
      // A key first, so the browser draws focus as it does for the keyboard; Tab would leave through the trap's guards.
      await page.keyboard.press("Shift");
      await page.locator(closeSel).first().focus();
      const closeFocused = await page.evaluate((s) => document.activeElement === document.querySelector(s), closeSel);
      const closeRing = await page.evaluate(focusRing, true);
      if (!closeFocused || !closeRing?.visible) fail("dialog.close-ring", { focused: closeFocused, ring: closeRing }, "a 2px ring on the × from the keyboard");
      else if (closeRing.clipped.length) fail("dialog.close-ring-clipped", closeRing.clipped.slice(0, 2), "the ring inside the dialog");
      await shot("dialog");

      // The guide's toast (ink) and the download list.
      await visit("notices");
      await surface("toast", '[data-testid="setup-toast"]', { ink: true });
      const transfers = await page.locator('[data-testid="blob-transfers"] > [role]').count();
      if (transfers !== 2) fail("downloads.count", transfers, "both downloads drawn");
      for (let i = 0; i < transfers; i++) {
        await surface(`download-${i}`, `[data-testid="blob-transfers"] > [role]:nth-child(${i + 1})`);
      }
      await shot("notices");

      // A screen's sync notices over its panes: replaced by another device, and panes dropped by an older one.
      await visit("screen-notices");
      const screenNotices = await page.locator('[data-fixture-root] [role="status"]').count();
      if (screenNotices !== 2) fail("screen-notices.count", screenNotices, "both notices drawn");
      for (let i = 0; i < screenNotices; i++) {
        await surface(`screen-notice-${i}`, `[data-fixture-root] [role="status"]:nth-child(${i + 1})`);
      }
      await shot("screen-notices");

      // The security page's contents, a sheet below 1280px.
      if (view.width < 1280) {
        await visit("security");
        await page.locator('[data-testid="security-toc-trigger"]').click();
        // The chapters inside are the page's own list (its 2px rail marks the chapter in view, as the page's column does): the sheet is checked here.
        await surface("contents-sheet", '[data-slot="sheet-content"]', { corners: ["6px", "6px", "0px", "0px"], shell: true });
        const chapter = await page.evaluate(() => {
          const current = document.querySelector('[data-slot="sheet-content"] [aria-current="location"]');
          const probe = document.body.appendChild(document.createElement("span"));
          probe.style.backgroundColor = "var(--color-selected)";
          const selected = getComputedStyle(probe).backgroundColor;
          probe.remove();
          return { bg: current ? getComputedStyle(current).backgroundColor : null, selected };
        });
        if (chapter.bg !== chapter.selected) fail("contents-sheet.current", chapter, "the chapter in view in selected");
        // Its × fills the sheet's 36px header under a finger: the keyboard ring inside the sheet's top edge.
        if (coarse) {
          await page.keyboard.press("Shift");
          await page.locator('[data-slot="sheet-content"] button[aria-label]').first().focus();
          const ring = await page.evaluate(focusRing, true);
          if (!ring?.visible) fail("contents-sheet.close-ring", ring, "a 2px ring on the × from the keyboard");
          else if (ring.clipped.length) fail("contents-sheet.close-ring-clipped", ring.clipped.slice(0, 2), "the ring inside the sheet");
        }
        await shot("contents-sheet");
      }

      // A running session's header under a finger, on a phone and at a tablet's width (a page of its own, `name`
      // header-tablet): the title keeps two characters' width beside the longest status, the row fits, and the four
      // buttons are 36px, side by side, inside the first row and above its line, each ring on its own button.
      const header = async (p, name) => {
        await p.goto(`${base}ui-audit/index.html?fixture=overlays&part=header&theme=${theme}`);
        await p.evaluate(() => document.fonts.ready);
        await p.waitForSelector('header [data-activity="working"]', { timeout: 10_000 });
        const h = await p.evaluate(() => {
          const header = document.querySelector("header");
          const row = header?.firstElementChild;
          const title = row?.querySelector("span[title]");
          const rb = row?.getBoundingClientRect();
          const buttons = row
            ? [...row.querySelectorAll("button")].map((b) => {
                const r = b.getBoundingClientRect();
                return { label: b.getAttribute("aria-label"), left: r.left, right: r.right, top: r.top, bottom: r.bottom, w: r.width, h: r.height };
              })
            : [];
          return {
            row: row ? { scrollWidth: row.scrollWidth, clientWidth: row.clientWidth, top: rb.top, bottom: rb.bottom - (parseFloat(getComputedStyle(row).borderBottomWidth) || 0) } : null,
            title: title ? { width: title.getBoundingClientRect().width, size: parseFloat(getComputedStyle(title).fontSize), text: title.textContent } : null,
            status: header?.querySelector('[data-activity="working"]')?.textContent ?? null,
            width: innerWidth,
            buttons,
          };
        });
        results.push({ ...scope, layer: name, ...h });
        if (!h.row || !h.title) fail(`${name}.found`, h, "the header's first row and its title");
        else {
          if (h.title.width < 2 * h.title.size) fail(`${name}.title`, h.title, "the title at least two characters wide (2em)");
          if (h.row.scrollWidth > h.row.clientWidth) fail(`${name}.overflow`, h.row, "the first row no wider than the screen");
        }
        const labelled = (re) => h.buttons.filter((b) => re.test(b.label ?? ""));
        const four = [/pin session/, /search in this session/, /jump to an input|going to this input|could not reach/, /session actions/].map(labelled);
        if (four.some((list) => list.length !== 1)) fail(`${name}.buttons`, h.buttons, "pin, search, the input list and ⋯ in the first row");
        for (const b of four.flat()) {
          if (!near(b.w, 36) || !near(b.h, 36)) fail(`${name}.button-size`, b, "36px under a finger");
          if (h.row && (b.top < h.row.top - 0.5 || b.bottom > h.row.bottom + 0.5)) fail(`${name}.button-in-row`, { button: b, row: { top: h.row.top, bottom: h.row.bottom }, width: h.width }, "inside the first row, above its line");
        }
        const row4 = four.flat().sort((a, b) => a.left - b.left);
        for (let i = 1; i < row4.length; i++) {
          if (!near(row4[i].left, row4[i - 1].right)) fail(`${name}.button-gap`, { from: row4[i - 1].label, to: row4[i].label, gap: row4[i].left - row4[i - 1].right }, "side by side, no gap");
        }
        // With no gap between them, each one's keyboard ring stays on its own button (and on the screen).
        for (const b of row4) {
          await p.keyboard.press("Shift");
          await p.locator(`header button[aria-label="${b.label}"]`).first().focus();
          const ring = await p.evaluate(focusRing, true);
          if (!ring?.visible) fail(`${name}.button-ring`, { label: b.label, ring }, "a 2px ring from the keyboard");
          else if (ring.box.left < b.left - 0.5 || ring.box.right > b.right + 0.5 || ring.clipped.length) {
            fail(`${name}.button-ring-inside`, { label: b.label, ring: ring.box, button: { left: b.left, right: b.right }, clipped: ring.clipped.length }, "the ring inside its own button");
          }
        }
        await snap(p, { path: `${out}/overlays-${name}-${theme}-${view.name}.png`, animations: "disabled" });
      };
      if (coarse) await header(page, "header");
      else {
        // A tablet: wider than a phone's layout, still under a finger.
        const tablet = await browser.newContext({ viewport: { width: 820, height: 1180 }, deviceScaleFactor: 1, hasTouch: true, isMobile: true });
        try {
          await header(await tablet.newPage(), "header-tablet");
        } finally {
          await tablet.close();
        }
      }
    } finally {
      await page.close();
    }
  };
}
