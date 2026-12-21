// Settings, devices, agents, quota, and unified accounts UI audit checks.
import { AUDIT_LANGS, cornerProblems, inspectVisualInvariants, measure } from "../lib/invariants.mjs";

export function createSettingsAndAccountsChecks(ctx) {
  const { base, out, results, failures, snap } = ctx;

async function auditSettings(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=settings&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(200);

  // Keyboard focus, as a keyboard user gets it.
  await page.locator('[data-audit-row="name"] input').focus();
  const inputFocus = await page.evaluate(() => {
    const e = document.querySelector('[data-audit-row="name"] input');
    const s = getComputedStyle(e);
    return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset };
  });
  await page.locator('[data-audit-row="grouping"] [data-active]').focus();
  const tabFocus = await page.evaluate(() => {
    const e = document.querySelector('[data-audit-row="grouping"] [data-active]');
    const s = getComputedStyle(e);
    return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset, bg: s.backgroundColor };
  });
  await page.locator('[data-audit-row="checkbox"] [data-audit-checkbox]').focus();
  await page.waitForTimeout(200);
  const checkboxFocus = await page.evaluate(() => {
    const box = document.querySelector('[data-audit-row="checkbox"] [data-audit-checkbox]');
    const s = box ? getComputedStyle(box) : null;
    return {
      focusVisible: box?.matches(":focus-visible") ?? null,
      width: s?.outlineWidth ?? null,
      style: s?.outlineStyle ?? null,
      color: s?.outlineColor ?? null,
      offset: s?.outlineOffset ?? null,
    };
  });

  const before = await measure(page);

  // The switches (one on, one off) at every font size the app offers: the
  // thumb 2px inside the track on top, bottom and its end, square, its corner
  // the track's less 2px (docs/ui-spec.md §2), and V1/V2 on track and thumb.
  const switches = [];
  for (const size of ["87.5%", "100%", "112.5%", "125%"]) {
    const fits = await page.evaluate(async (size) => {
      document.documentElement.style.fontSize = size;
      await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
      return [...document.querySelectorAll("[data-audit-switch-track]")].map((track) => {
        const thumb = track.firstElementChild;
        const t = track.getBoundingClientRect();
        const b = thumb.getBoundingClientRect();
        const r = (n) => +n.toFixed(2);
        return {
          on: track.closest('[role="switch"]')?.getAttribute("aria-checked") === "true",
          track: { w: r(t.width), h: r(t.height), radius: getComputedStyle(track).borderTopLeftRadius },
          thumb: { w: r(b.width), h: r(b.height), radius: getComputedStyle(thumb).borderTopLeftRadius },
          inset: { top: r(b.top - t.top), bottom: r(t.bottom - b.bottom), start: r(b.left - t.left), end: r(t.right - b.right) },
        };
      });
    }, size);
    const shapes = (await inspectVisualInvariants(page, { only: "[data-audit-switch-track], [data-audit-switch-track] *" })).invalidRadiusShadow;
    switches.push({ size, fits, shapes });
  }
  await page.evaluate(async () => {
    document.documentElement.style.fontSize = "";
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  });

  const trigger = page.locator('[data-audit-row="model"] button');
  const baseBorder = await trigger.evaluate((e) => getComputedStyle(e).borderColor);
  await trigger.hover();
  await page.waitForTimeout(200);
  const hoverBorder = await trigger.evaluate((e) => getComputedStyle(e).borderColor);
  await trigger.click();
  await page.waitForTimeout(250);
  // Move the highlight off the selected row: a selected row must stay
  // distinguishable from an unhighlighted normal one, not only while focused.
  await page.keyboard.press("ArrowDown");
  await page.waitForTimeout(150);
  const open = await page.evaluate(() => {
    const style = (e) => {
      const s = getComputedStyle(e);
      return { font: s.fontFamily, size: s.fontSize, color: s.color, bg: s.backgroundColor, padding: s.padding, radius: s.borderRadius, transform: s.transform, borderLeft: `${s.borderLeftWidth} ${s.borderLeftColor}` };
    };
    const rect = (e) => {
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const lists = [...document.querySelectorAll('[role="listbox"]')];
    const list = lists.at(-1);
    const options = [...(list?.querySelectorAll('[role="option"]') ?? [])];
    const selected = options.find((o) => o.hasAttribute("data-selected"));
    const normal = options.find((o) => !o.hasAttribute("data-selected") && !o.hasAttribute("data-highlighted"));
    const chevron = document.querySelector('[data-audit-row="model"] button svg');
    // The rotation lives on the icon's wrapper (`[&>svg]:size-…`), not on the
    // Phosphor `<svg>` itself.
    const chevronIcon = chevron?.parentElement;
    const trigger = document.querySelector('[data-audit-row="model"] button');
    return {
      list: { rect: rect(list), style: style(list), text: (list?.innerText ?? "").trim() },
      options: options.map((o) => ({ text: o.textContent?.trim(), rect: rect(o), style: style(o) })),
      selected: selected ? { style: style(selected), check: !!selected.querySelector("svg") } : null,
      normal: normal ? { style: style(normal) } : null,
      // Tailwind v4 turns `rotate-180` into the individual `rotate` property,
      // so `transform` stays "none" on a rotated element.
      chevron: chevron && chevronIcon ? { transform: getComputedStyle(chevronIcon).transform, rotate: getComputedStyle(chevronIcon).rotate, class: chevronIcon.getAttribute("class") } : null,
      triggerAttrs: trigger ? Object.fromEntries([...trigger.attributes].map((a) => [a.name, a.value])) : null,
    };
  });
  await snap(page, { path: `${out}/select-open-${theme}-${view.name}.png` });
  // The open list as it is on the page (its portal and rows): V1/V2 with the
  // first and then the last row highlighted, and where those rows and the
  // chosen one sit: 2px in from the list's edge on both axes, a corner the
  // list's less 2px (docs/ui-spec.md §2).
  const rows = {};
  for (const [end, key] of [["first", "Home"], ["last", "End"]]) {
    await page.keyboard.press(key);
    await page.waitForTimeout(150);
    rows[end] = await page.evaluate((end) => {
      const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
      const popup = list?.closest('[class*="shadow-popover"]') ?? list;
      if (!popup) return null;
      popup.setAttribute("data-audit-open-list", "");
      const options = [...list.querySelectorAll('[role="option"]')];
      const fit = (row) => {
        if (!row) return null;
        const p = popup.getBoundingClientRect();
        const b = row.getBoundingClientRect();
        const r = (n) => +n.toFixed(2);
        const rs = getComputedStyle(row);
        return {
          text: (row.textContent ?? "").trim(),
          highlighted: row.hasAttribute("data-highlighted"),
          bg: rs.backgroundColor,
          inset: { left: r(b.left - p.left), right: r(p.right - b.right), top: r(b.top - p.top), bottom: r(p.bottom - b.bottom) },
          radius: [rs.borderTopLeftRadius, rs.borderTopRightRadius, rs.borderBottomRightRadius, rs.borderBottomLeftRadius],
        };
      };
      return {
        listRadius: getComputedStyle(popup).borderTopLeftRadius,
        row: fit(end === "first" ? options[0] : options.at(-1)),
        chosen: fit(options.find((o) => o.hasAttribute("data-selected"))),
      };
    }, end);
    rows[end].shapes = (await inspectVisualInvariants(page, { rootSelector: "[data-audit-open-list]", fallbackBody: false })).invalidRadiusShadow;
  }
  await page.keyboard.press("Escape");
  await page.waitForTimeout(350);
  await page.waitForFunction(() => !document.querySelector('[role="listbox"]'), undefined, { timeout: 2000 }).catch(() => undefined);

  // The empty state: open the select with no options.
  await page.locator('[data-audit-row="empty"] button').click();
  await page.waitForTimeout(250);
  const empty = await page.evaluate(() => {
    const lists = [...document.querySelectorAll('[role="listbox"]')];
    const list = lists.at(-1);
    return { text: (list?.innerText ?? "").trim(), html: (list?.innerHTML ?? "").trim(), open: lists.length > 0 };
  });
  await snap(page, { path: `${out}/select-empty-${theme}-${view.name}.png` });
  await page.keyboard.press("Escape");

  await snap(page, { path: `${out}/settings-${theme}-${view.name}.png` });

  const record = { mode: "fixture", theme, viewport: view.name, inputFocus, tabFocus, checkboxFocus, before, switches, select: { baseBorder, hoverBorder, open, rows }, empty };
  results.push(record);

  // ---- target invariants (docs/ui-spec.md) ----
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, id, actual, expected });
  const desktop = view.name === "desktop";
  const fieldH = desktop ? 32 : 40;
  const rowH = desktop ? 32 : 44;
  const focusVisible = (f) => f.style !== "none" && parseFloat(f.width) >= 2 && f.color !== "rgba(0, 0, 0, 0)";
  if (!focusVisible(inputFocus)) fail("focus.input", inputFocus, "2px visible outline");
  // A ring outside the element sits on the page, not on the element's own
  // ink fill: compare it against the page background when it is offset out.
  const tabRingVisible =
    tabFocus.style !== "none" &&
    parseFloat(tabFocus.width) >= 2 &&
    (parseFloat(tabFocus.offset) >= 0 ? tabFocus.color !== before.pageBg : tabFocus.color !== tabFocus.bg);
  if (!tabRingVisible) fail("focus.tab", tabFocus, "visible ring outside the ink fill");
  const switchTrack = before.switchTrack;
  if (!switchTrack || Math.round(switchTrack.w) !== 24 || Math.round(switchTrack.h) !== 14) {
    fail("choice.switch-track", switchTrack, "24 x 14 px");
  }
  if (!desktop && (!before.switchButton || before.switchButton.h < 36)) fail("choice.switch-touch", before.switchButton?.h, ">= 36px on a coarse pointer");
  const wantBox = desktop ? 14 : 16;
  if (!before.checkboxBox || before.checkboxBox.w < wantBox - 1 || before.checkboxBox.h < wantBox - 1) {
    fail("choice.checkbox", before.checkboxBox, `${wantBox} x ${wantBox} px`);
  }
  if (!before.checkboxBoxStyle || before.checkboxBoxStyle.bg === "rgba(0, 0, 0, 0)" || before.checkboxCheck?.opacity !== "1") {
    fail("choice.checkbox-checked", { bg: before.checkboxBoxStyle?.bg, check: before.checkboxCheck }, "an ink box with a visible check when chosen");
  }
  if (checkboxFocus.focusVisible && (checkboxFocus.style === "none" || parseFloat(checkboxFocus.width) < 2 || checkboxFocus.color === before.pageBg)) {
    fail("choice.checkbox-focus", checkboxFocus, "a visible 2px ring on the box");
  }
  if (before.trigger.rect.h < fieldH) fail("size.trigger", before.trigger.rect.h, `>= ${fieldH}px`);
  if (before.input.rect.h < fieldH) fail("size.input", before.input.rect.h, `>= ${fieldH}px`);
  if (parseFloat(before.effort.style.size) < 13) fail("type.value", before.effort.style.size, ">= 13px");
  if (/mono|Menlo|Consolas|SFMono/i.test(before.effort.style.font)) fail("type.value-family", before.effort.style.font, "sans for a plain value");
  if (desktop) {
    const widths = before.rows.filter((r) => r.control).map((r) => r.control.w);
    const spread = Math.max(...widths) - Math.min(...widths);
    if (spread > 1) fail("layout.control-widths", widths, "one control column, spread <= 1px");
    const rights = before.rows.filter((r) => r.control).map((r) => r.control.x + r.control.w);
    const rightSpread = Math.max(...rights) - Math.min(...rights);
    if (rightSpread > 1) fail("layout.control-right-edge", rights, "controls share one right edge, spread <= 1px");
  }
  // A coarse pointer has no hover: the phone's state is open/pressed instead.
  if (desktop && baseBorder === hoverBorder) fail("select.hover", hoverBorder, "a border change on hover");
  const chevronTurned = open.chevron && (open.chevron.rotate === "180deg" || /matrix\(-1/.test(open.chevron.transform));
  if (!chevronTurned) fail("select.chevron", open.chevron, "rotated ~180deg while open");
  if (!open.options.length) fail("select.options", 0, "at least one option");
  const itemH = open.options[0]?.rect.h ?? 0;
  if (itemH < rowH) fail("select.row-height", itemH, `>= ${rowH}px`);
  const selected = open.selected?.style;
  const normal = open.normal?.style;
  if (!selected || !normal) fail("select.selected", null, "a selected and a normal option");
  else if (selected.bg === normal.bg && selected.weight === normal.weight && selected.color === normal.color && selected.borderLeft === normal.borderLeft) {
    fail("select.selected", { bg: selected.bg, weight: selected.weight }, "a selected row that stays distinct from an unhighlighted normal one");
  }
  if (!open.selected?.check) fail("select.check", null, "a check on the selected row");
  if (!empty.open || !empty.text) fail("select.empty", empty, "an open list with a sentence when there are no options");
  const near = (a, b) => Math.abs(a - b) <= 0.6;
  for (const end of ["first", "last"]) {
    const at = rows[end];
    const row = at?.row;
    const want = parseFloat(at?.listRadius ?? "0") - 2;
    const sides = end === "first" ? ["left", "right", "top"] : ["left", "right", "bottom"];
    if (!row || !row.highlighted || row.bg === "rgba(0, 0, 0, 0)") fail(`select.${end}-row`, row, `the ${end} row highlighted, with a fill`);
    else if (!sides.every((side) => near(row.inset[side], 2)) || !row.radius.every((r) => near(parseFloat(r), want))) {
      fail(`select.${end}-row`, { inset: row.inset, radius: row.radius, list: at.listRadius }, `2px in on ${sides.join("/")}, ${want}px corners (the list's less 2px)`);
    }
    const chosen = at?.chosen;
    if (!chosen || !near(chosen.inset.left, 2) || !near(chosen.inset.right, 2) || !chosen.radius.every((r) => near(parseFloat(r), want))) {
      fail("select.chosen-row", chosen, `the chosen row 2px in on both sides, ${want}px corners`);
    }
    if (at?.shapes.length) fail("select.radius-shadow", { end, shapes: at.shapes.slice(0, 5) }, "V1/V2 on the open list and its rows");
  }
  for (const { size, fits, shapes } of switches) {
    if (fits.length < 2 || !fits.some((f) => f.on) || !fits.some((f) => !f.on)) fail("choice.switch-states", { size, fits }, "a switch on and one off");
    for (const f of fits) {
      const end = f.on ? f.inset.end : f.inset.start;
      const want = parseFloat(f.track.radius) - 2;
      if (!near(f.inset.top, 2) || !near(f.inset.bottom, 2) || !near(end, 2) || !near(f.thumb.w, f.thumb.h) || !near(parseFloat(f.thumb.radius), want)) {
        fail("choice.switch-thumb", { size, ...f }, `the thumb square and 2px in on top, bottom and its ${f.on ? "right" : "left"} end, a ${want}px corner`);
      }
    }
    if (shapes.length) fail("choice.switch-radius-shadow", { size, shapes: shapes.slice(0, 5) }, "V1/V2 on the switch's track and thumb");
  }
  if (before.invalidBorders.length) fail("visual.radius-shadow", before.invalidBorders, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
  await page.close();
}


async function auditDevices(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=devices&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(250);

  const snapshot = () =>
    page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const list = document.querySelector('[data-testid="device-list"]');
      const card = document.querySelector('li[data-testid^="device-"]');
      const summary = card?.querySelector("summary");
      const name = card?.querySelector('[data-testid^="name-"]');
      return {
        list: { rect: rect(list), columns: cs(list)?.gridTemplateColumns ?? "", gap: cs(list)?.gap ?? "" },
        count: document.querySelectorAll('li[data-testid^="device-"]').length,
        card: card
          ? {
              rect: rect(card),
              borderW: cs(card).borderTopWidth,
              border: cs(card).borderTopColor,
              padding: cs(card).padding,
              radius: cs(card).borderRadius,
              bg: cs(card).backgroundColor,
            }
          : null,
        summary: summary ? { rect: rect(summary), bg: cs(summary).backgroundColor } : null,
        name: name ? { decoration: cs(name).textDecorationLine } : null,
        heads: [...document.querySelectorAll('li[data-testid^="device-"]')]
          .filter((c) => c.dataset.status === "active")
          .map((c) => {
            const headName = c.querySelector('[data-testid^="name-"]');
            const group = c.querySelector('[data-testid="row-badges"]');
            const box = group?.getBoundingClientRect() ?? null;
            return {
              name: (headName?.textContent ?? "").trim(),
              nameWidth: headName?.clientWidth ?? 0,
              nameFull: headName ? headName.scrollWidth <= headName.clientWidth + 1 : true,
              badges: group
                ? [...group.children]
                    .filter((b) => b.getBoundingClientRect().width > 0)
                    .map((b) => {
                      const r = b.getBoundingClientRect();
                      return { text: (b.textContent ?? "").trim(), width: +r.width.toFixed(1), whole: box ? r.left >= box.left - 0.5 && r.right <= box.right + 0.5 && r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5 : true };
                    })
                : [],
            };
          }),
        cards: [...document.querySelectorAll('li[data-testid^="device-"]')].map((c) => rect(c)),
        overflow: {
          doc: document.documentElement.scrollWidth,
          win: window.innerWidth,
          listScroll: list?.scrollWidth ?? 0,
          listClient: list?.clientWidth ?? 0,
        },
        pageBg: cs(document.body).backgroundColor,
        root: (() => {
          const r = document.querySelector("[data-fixture-root]");
          const s = r ? getComputedStyle(r) : null;
          return r ? { w: r.getBoundingClientRect().width, type: s.containerType, name: s.containerName } : null;
        })(),
        cardClass: card?.className ?? null,
      };
    });

  const before = await snapshot();
  await snap(page, { path: `${out}/devices-${theme}-${view.name}.png` });
  await page.locator('li[data-testid^="device-"] summary').first().hover();
  await page.waitForTimeout(200);
  const hover = await snapshot();
  await snap(page, { path: `${out}/devices-hover-${theme}-${view.name}.png` });
  results.push({ mode: "devices", theme, viewport: view.name, before, hover });

  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "devices", id, actual, expected });
  const desktop = view.name === "desktop";
  const columns = before.list.columns.split(/\s+/).filter(Boolean).length;
  if (!before.card || before.count < 2) fail("devices.cards", before.count, "the five fixture devices");
  if (desktop) {
    if (columns < 2) fail("devices.columns", before.list.columns, ">= 2 card columns");
    if (before.card?.borderW !== "1px") fail("devices.card-frame", before.card?.borderW, "a 1px card frame");
    if (before.card?.padding !== "16px") fail("devices.card-padding", before.card?.padding, "16px");
    const cardCorners = await cornerProblems(page, 'li[data-testid^="device-"]');
    if (!before.card || cardCorners.length) fail("devices.card-radius", { radius: before.card?.radius, corners: cardCorners }, "every card's corners on the ladder (V1)");
    if ((before.card?.rect.h ?? 0) < 88) fail("devices.card-height", before.card?.rect.h, ">= 88px");
    if (!(before.cards[0]?.h > before.cards[1]?.h)) {
      fail("devices.card-self-start", before.cards.slice(0, 3), "a taller card does not stretch its row");
    }
    if (before.cards[0]?.y !== before.cards[1]?.y) fail("devices.card-top", before.cards.slice(0, 2), "cards in a row start together");
    if (before.card?.border === hover.card?.border) fail("devices.hover-frame", hover.card?.border, "a border change on hover");
    if (hover.summary?.bg !== before.summary?.bg) fail("devices.hover-fill", hover.summary?.bg, "no row-wide fill on hover");
    if (hover.name?.decoration !== "underline") fail("devices.hover-name", hover.name?.decoration, "an underlined name on hover");
    for (const head of before.heads) {
      if (!head.nameFull) fail("devices.head-name", { name: head.name, width: head.nameWidth }, "the name fits its head, not truncated");
      for (const badge of head.badges) if (!badge.whole) fail("devices.head-badge", badge, "the badge is drawn whole inside the head");
    }
  }
  if (before.overflow.doc > before.overflow.win + 1 || before.overflow.listScroll > before.overflow.listClient + 1) {
    fail("devices.overflow", before.overflow, "no horizontal overflow");
  }
  if (!desktop) {
    if (columns !== 1) fail("devices.mobile-columns", before.list.columns, "one column");
    if (before.card?.borderW !== "0px") fail("devices.mobile-row", before.card?.borderW, "no card frame below 44rem");
    if (Math.round(before.summary?.rect.h ?? 0) !== 56) fail("devices.mobile-row-height", before.summary?.rect.h, "56px");
  }
  await page.close();
}

/**
 * Settings › Agents & accounts (`?fixture=agents`): the unified page header
 * (with combined red/amber signals and sole `+ add` primary button, no legacy
 * tab strip); the lower provider section headers (ACP and Instant chat); the
 * ACP card grid — three columns on a desktop sheet, one on a phone — with the
 * text kept to the 48rem column; the details dialog with its error well; the
 * empty state's preset cards.
 */
async function auditAgents(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "agents", id, actual, expected });
  const desktop = view.name === "desktop";
  const snapshot = () =>
    page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const legacyTabs = document.querySelectorAll('[role="tablist"], [role="tab"]').length;
      const pageHeaderEl = document.querySelector("[data-agents-header]");
      const pageHeading = pageHeaderEl?.querySelector("h2") ?? null;
      const addEntry = pageHeaderEl?.querySelector("[data-add-entry]") ?? null;
      const pageHeader = pageHeaderEl
        ? {
            rect: rect(pageHeaderEl),
            headingRect: rect(pageHeading),
            addRect: rect(addEntry),
            bg: cs(pageHeaderEl).backgroundColor,
            borderBottom: cs(pageHeaderEl).borderBottomWidth,
            headingSize: pageHeading ? cs(pageHeading).fontSize : null,
            headingWeight: pageHeading ? Number(cs(pageHeading).fontWeight) : null,
            addPrimary: addEntry?.getAttribute("data-variant") === "primary",
            dangerText: pageHeaderEl.querySelector('[data-signal="failed"]')?.textContent?.trim() ?? null,
            warnText: pageHeaderEl.querySelector('[data-signal="warn"]')?.textContent?.trim() ?? null,
          }
        : null;
      const headers = [...document.querySelectorAll("[data-provider-header]")].map((h) => {
        const heading = h.querySelector("h2");
        return {
          id: h.getAttribute("data-provider-header"),
          rect: rect(h),
          bg: cs(h).backgroundColor,
          borderBottom: cs(h).borderBottomWidth,
          headingSize: heading ? cs(heading).fontSize : null,
          headingWeight: heading ? Number(cs(heading).fontWeight) : null,
          dangerText: h.querySelector('[data-signal="failed"]')?.textContent?.trim() ?? null,
          warnText: h.querySelector('[data-signal="warn"]')?.textContent?.trim() ?? null,
        };
      });
      const grid = document.querySelector("[data-acp-grid]") ?? document.querySelector("[data-acp-preset]")?.closest("ul");
      const cards = [...document.querySelectorAll("[data-acp-card], [data-acp-preset] > button, [data-add-card]")];
      const card = document.querySelector("[data-acp-card]") ?? document.querySelector("[data-acp-preset] > button");
      // The ACP section's lead: a `SettingsHint` in the panel's `SettingsColumn`.
      const hint = document.querySelector('[data-provider-panel="acp"] > div:first-child > p');
      const details = document.querySelector("[data-acp-details]");
      const well = details?.querySelector('pre[data-signal="failed"]');
      return {
        legacyTabs,
        pageHeader,
        headers,
        grid: grid ? { rect: rect(grid), columns: cs(grid).gridTemplateColumns } : null,
        cards: cards.map((c) => rect(c)),
        card: card ? { borderW: cs(card).borderTopWidth, border: cs(card).borderTopColor, radius: cs(card).borderRadius, padding: cs(card).padding } : null,
        hint: rect(hint),
        details: details ? { rect: rect(details.closest('[role="dialog"]') ?? details), well: well ? { color: cs(well).color, font: cs(well).fontFamily } : null } : null,
        presets: document.querySelectorAll("[data-acp-preset]").length,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      };
    });
  // V1/V2 on the page's controls, cards, wells and lists.
  const shapes = () => inspectVisualInvariants(page, { only: "button,a,input,[role=tab],li,pre,dl" }).then((v) => v.invalidRadiusShadow);
  for (const which of ["cards", "details", "empty"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=agents&view=${which}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(250);
    const before = { ...(await snapshot()), invalid: await shapes() };
    await snap(page, { path: `${out}/agents-${which}-${theme}-${view.name}.png` });
    results.push({ mode: "agents", view: which, theme, viewport: view.name, before });
    if (which === "cards") {
      if (before.legacyTabs !== 0) fail("agents.no-tab-strip", before.legacyTabs, "0 tablist/tab roles on the unified single page");
      const ph = before.pageHeader;
      const phAddFlushRight =
        ph?.rect &&
        ph?.headingRect &&
        ph?.addRect &&
        ph.rect.x + ph.rect.w - (ph.addRect.x + ph.addRect.w) <= 16 &&
        Math.abs(ph.addRect.y - ph.headingRect.y) <= 12 &&
        ph.addRect.x >= ph.headingRect.x + ph.headingRect.w - 1;
      if (
        !ph ||
        ph.borderBottom !== "0px" ||
        ph.bg !== "rgba(0, 0, 0, 0)" ||
        ph.headingSize !== "14px" ||
        (ph.headingWeight ?? 0) < 600 ||
        !ph.addPrimary ||
        !phAddFlushRight ||
        !ph.dangerText ||
        !ph.warnText
      ) {
        fail(
          "agents.page-header",
          { ...ph, phAddFlushRight },
          "transparent borderless SettingsHeader (14px semibold h2, primary + add flush right on row 1, combined red & amber signals)",
        );
      }
      if (
        before.headers.map((h) => h.id).join(",") !== "acp,chat" ||
        before.headers.some((h) => h.borderBottom !== "0px" || h.bg !== "rgba(0, 0, 0, 0)" || h.headingSize !== "14px" || (h.headingWeight ?? 0) < 600)
      ) {
        fail("agents.section-headers", before.headers, "two transparent borderless SettingsHeader lower section headers (acp, chat; 14px semibold h2)");
      }
      const [acpH, chatH] = before.headers;
      if (!acpH?.dangerText || acpH?.warnText || chatH?.dangerText || chatH?.warnText) {
        fail("agents.section-signals", before.headers, "ACP shows red signal, Chat shows none");
      }
      const columns = before.grid?.columns.split(/\s+/).filter(Boolean).length ?? 0;
      if (desktop && columns < 3) fail("agents.columns", before.grid?.columns, ">= 3 card columns on a desktop sheet");
      if (!desktop && columns !== 1) fail("agents.mobile-columns", before.grid?.columns, "one column on a phone");
      if (before.card?.borderW !== "1px") fail("agents.card-frame", before.card?.borderW, "a 1px card frame");
      const cardCorners = await cornerProblems(page, "[data-acp-card], [data-acp-preset] > button");
      if (!before.card || cardCorners.length) fail("agents.card-radius", { radius: before.card?.radius, corners: cardCorners }, "every card's corners on the ladder (V1)");
      const firstRow = before.cards.filter((c) => c && Math.abs(c.y - before.cards[0].y) < 1);
      if (new Set(firstRow.map((c) => Math.round(c.h))).size > 1) fail("agents.card-height", firstRow, "one height per row");
      if (!before.hint || before.hint.w > 768.5) fail("agents.text-column", before.hint?.w ?? null, "the ACP lead, within 48rem");
      if (desktop) {
        await page.locator("[data-acp-card]").first().hover();
        await page.waitForTimeout(200);
        const hover = await snapshot();
        if (hover.card?.border === before.card?.border) fail("agents.hover-frame", hover.card?.border, "a border change on hover");
      }
    }
    if (which === "details") {
      if (!before.details?.well) fail("agents.details-error", before.details, "the failed check's error in a well");
      else if (!/mono|Menlo|Consolas|SFMono/i.test(before.details.well.font)) fail("agents.details-error-font", before.details.well.font, "monospaced");
      if ((before.details?.rect.w ?? 0) > 512.5) fail("agents.details-width", before.details?.rect.w, "<= 32rem");
    }
    if (which === "empty") {
      if (before.presets < 2) fail("agents.presets", before.presets, "the built-in presets as start cards");
      const acpHeader = before.headers.find((h) => h.id === "acp");
      if (acpHeader?.dangerText || acpHeader?.warnText) fail("agents.empty-signals", acpHeader, "no ACP failure signal when empty");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("agents.overflow", before.overflow, "no horizontal overflow");
    if (before.invalid.length) fail("agents.radius-shadow", before.invalid, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
  }
  await page.close();
}


async function auditQuota(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ id, theme, viewport: view.name, actual, expected });

  for (const lang of ["en", "zh-CN"]) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=quota&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root] [data-quota-card]");
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
    await page.waitForTimeout(100);

    const visuals = await inspectVisualInvariants(page, { skipFormControls: true });
    const measured = {
      ...(await page.evaluate(() => {
        const cards = [...document.querySelectorAll('[data-audit-row="composer-popover"] [data-quota-card]')].map((el) => ({
          role: el.getAttribute("data-quota-card"),
          text: el.textContent ?? "",
          warnSignals: [...el.querySelectorAll('[data-signal="warn"]')].map((w) => (w.textContent ?? "").trim()),
        }));
        const settingsText = document.querySelector('[data-audit-row="settings-accounts"]')?.textContent ?? "";
        return {
          overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
          cards,
          settingsText,
        };
      })),
      ...visuals,
    };
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/quota${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "quota", lang, theme, viewport: view.name, ...measured });

    if (measured.overflow.doc > measured.overflow.win + 1) {
      fail("quota.overflow", { lang, ...measured.overflow }, "no horizontal overflow");
    }
    if (measured.invalidRadiusShadow.length) {
      fail("quota.radius-shadow", { lang, items: measured.invalidRadiusShadow.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    }
    if (measured.invalidBorderW.length) {
      fail("quota.border-width", { lang, items: measured.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    }
    if (measured.invalidColor.length) {
      fail("quota.color", { lang, items: measured.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal markers");
    }
    if (measured.cards.length !== 5) {
      fail("quota.card-count", { lang, count: measured.cards.length }, "4 synthetic accounts + local login card");
    }
    const firstCard = measured.cards[0];
    if (!firstCard || firstCard.role !== "current" || !firstCard.text.includes("Alpha")) {
      fail("quota.active-first", { lang, firstCard }, "bound account Alpha renders first above local login");
    }
    if (firstCard && /usage login expired|用量登录已失效/.test(firstCard.text)) {
      fail("quota.fresh-hides-expired-banner", { lang, text: firstCard.text }, "fresh session reading hides usage login expired on composer card");
    }
    const popoverAll = measured.cards.map((c) => c.text).join("\n");
    if (/now\s*·/.test(popoverAll)) {
      fail("quota.no-past-reset-windows", { lang, popoverAll }, "past-reset windows are never shown with 'now ·'");
    }
    const betaCard = measured.cards.find((c) => c.text.includes("Beta"));
    if (!betaCard || /\b5h\b/.test(betaCard.text) || !/weekly/.test(betaCard.text)) {
      fail("quota.weekly-only-no-5h", { lang, betaCard }, "weekly-only account renders weekly without inventing 5h");
    }
    const gammaCard = measured.cards.find((c) => c.text.includes("Gamma"));
    const deltaCard = measured.cards.find((c) => c.text.includes("Delta"));
    const emptyPattern = lang === "zh-CN" ? /暂无当前数据/ : /no current data/;
    if (!gammaCard || !emptyPattern.test(gammaCard.text)) {
      fail("quota.idle-empty-state", { lang, gammaCard }, "idle account shows clean 'no current data' state");
    }
    if (!deltaCard || !emptyPattern.test(deltaCard.text) || /\b5h\b/.test(deltaCard.text)) {
      fail("quota.expired-windows-hidden", { lang, deltaCard }, "account with only past-reset windows shows 'no current data' and hides expired rows");
    }
    const expiredRe = lang === "zh-CN" ? /用量登录已失效/ : /usage login expired/;
    if (!deltaCard || !expiredRe.test(deltaCard.text)) {
      fail("quota.stale-shows-expired-banner", { lang, deltaCard }, "stale account Delta surfaces the usage login expired banner on composer card");
    }
    if (!deltaCard || !deltaCard.warnSignals.some((w) => expiredRe.test(w))) {
      fail("quota.stale-banner-warn-signal", { lang, deltaCard }, "usage login expired banner carries data-signal=warn");
    }
    if (lang === "en" && !/usage login expired · only affects the idle-time fallback/.test(measured.settingsText)) {
      fail("quota.settings-keeps-idle-notice-en", measured.settingsText, "real Settings AccountRow keeps the faint idle-fallback expired note");
    }
    if (lang === "zh-CN") {
      if (/已过期/.test(popoverAll)) {
        fail("quota.zh-cn-stale-wording", popoverAll, "zh-CN stale wording uses 数据较旧 rather than 已过期");
      }
      if (!/数据较旧/.test(popoverAll)) {
        fail("quota.zh-cn-stale-present", popoverAll, "zh-CN stale cards show 数据较旧");
      }
      if (!/用量登录已失效 · 仅影响空闲时的兜底刷新/.test(measured.settingsText)) {
        fail("quota.settings-keeps-idle-notice", measured.settingsText, "real Settings AccountRow keeps the faint idle-fallback expired note");
      }
    }
  }
  await page.close();
}

/**
 * Settings › Agents & accounts, unified single page (`?fixture=accounts`):
 * the real AgentsSection (unified page header with `+ add` two-step modal,
 * 2-row default bar, single 5-column sortable account list with leading type
 * column, shared limit log, ACP card grid, instant chat) against synthetic
 * data only. Verifies V1–V5/V10, page header & lower section signals, single
 * shared limit log, type/rotation/action-rail alignment, sortable drag handles,
 * two-step `+ add` modal, collapsed/expanded auto-compact editors (plus
 * warn/saved/cleared/old-device), hover states, expanded limit log, and 18px
 * session-header RestChip height.
 */
/** The voice provider list and its form, open to add and to edit (`?fixture=voice`). */
const VOICE_FORMS = [null, "add", "edit"];

/**
 * Settings › Voice input (`?fixture=voice`): the list and the form, in each
 * language the app ships. V1–V5 over the list and the open dialog; the
 * spec's sizes (§2: 28px actions, 32px fields, 40px on a phone); one
 * default, one missing key flagged as a warn signal, the key field a
 * password field that opens empty; no English left on a translated page;
 * nothing wider than the page.
 */
async function auditVoice(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "voice", id, actual, expected });
  const fieldHeight = view.name === "mobile" ? 40 : 32;
  for (const lang of AUDIT_LANGS) {
    for (const form of VOICE_FORMS) {
      await page.goto(`${base}ui-audit/index.html?fixture=voice&lang=${lang}&theme=${theme}${form ? `&form=${form}` : ""}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root] [data-voice-list] [data-voice-provider]");
      if (form) await page.waitForSelector(`[data-voice-modal="${form}"]`);
      await page.waitForTimeout(150);
      const visuals = await inspectVisualInvariants(page, { extraSelectors: ['[role="dialog"]'], skipFormControls: true });
      const seen = await page.evaluate(() => {
        const height = (el) => Math.round(el.getBoundingClientRect().height);
        const visible = (el) => el.getBoundingClientRect().width > 0;
        const modal = document.querySelector("[data-voice-modal]");
        const key = modal?.querySelector("[data-voice-key-input]");
        return {
          rows: document.querySelectorAll("[data-voice-provider]").length,
          defaults: document.querySelectorAll("[data-voice-default-badge]").length,
          missing: [...document.querySelectorAll('[data-voice-key="missing"]')].map((el) => el.querySelector('[data-signal="warn"]') !== null),
          actions: [...document.querySelectorAll("[data-voice-section] button, [data-voice-modal] button[data-variant]")]
            .filter(visible)
            .map((el) => ({ text: el.textContent?.trim() ?? "", h: height(el) })),
          fields: modal
            ? [...modal.querySelectorAll("input, button[role='combobox']")]
                .filter((el) => visible(el) && el.type !== "hidden" && el.getAttribute("aria-hidden") !== "true")
                .map((el) => height(el))
            : [],
          keyType: key?.getAttribute("type") ?? null,
          keyValue: key ? key.value : null,
          addText: document.querySelector("[data-voice-add]")?.textContent?.trim() ?? null,
          overflow: document.documentElement.scrollWidth > window.innerWidth + 1,
        };
      });
      const tag = `${form ?? "list"}${lang === "en" ? "" : `-${lang}`}`;
      await snap(page, { path: `${out}/voice-${tag}-${theme}-${view.name}.png`, animations: "disabled" });
      results.push({ mode: "voice", form, lang, theme, viewport: view.name, ...seen, visuals });
      const where = { form, lang };
      if (visuals.invalidRadiusShadow.length) fail("voice.V1-V2", { ...where, found: visuals.invalidRadiusShadow.slice(0, 3) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
      if (visuals.invalidBorderW.length) fail("voice.V3", { ...where, found: visuals.invalidBorderW.slice(0, 3) }, "1px rules");
      if (visuals.invalidColor.length) fail("voice.V4", { ...where, found: visuals.invalidColor.slice(0, 3) }, "colour only on signals");
      if (seen.rows !== 4 || seen.defaults !== 1) fail("voice.list", { ...where, rows: seen.rows, defaults: seen.defaults }, "four providers, one default");
      if (seen.missing.length !== 1 || !seen.missing[0]) fail("voice.missing-key", { ...where, missing: seen.missing }, "the provider without a key flagged as a warn signal");
      const badActions = seen.actions.filter((a) => a.h !== 28);
      if (badActions.length) fail("voice.actions", { ...where, found: badActions }, "28px settings and dialog actions");
      const badFields = seen.fields.filter((h) => h !== fieldHeight);
      if (badFields.length) fail("voice.fields", { ...where, found: seen.fields }, `${fieldHeight}px fields`);
      if (form && (seen.keyType !== "password" || seen.keyValue !== "")) fail("voice.key-field", { ...where, type: seen.keyType }, "a password field that opens empty");
      if (lang !== "en" && seen.addText === "add provider") fail("voice.translated", where, "the add button in the page's language");
      if (seen.overflow) fail("voice.overflow", where, "nothing wider than the page");
    }
  }
  await page.close();
}

async function auditAccounts(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ id, theme, viewport: view.name, actual, expected });
  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=accounts&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-fixture-root] [data-account-list] [data-account-row]");
  await page.waitForSelector("[data-fixture-root] [data-acp-card]");
  await page.waitForTimeout(150);
  const fitHeight = async () => {
    const tall = await page.evaluate(() => {
      const sheet = document.querySelector("[data-settings-page]") ?? document.querySelector("[data-sheet]");
      const root = document.querySelector("[data-fixture-root]");
      return Math.ceil(
        Math.max(
          sheet?.scrollHeight ?? 0,
          sheet?.getBoundingClientRect().height ?? 0,
          root?.getBoundingClientRect().height ?? 0,
        ),
      );
    });
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 24) });
    await page.waitForTimeout(100);
  };
  await fitHeight();

  const measureVisuals = async () => {
    const visuals = await inspectVisualInvariants(page, { skipFormControls: true });
    const details = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const rootBox = (
        root.querySelector("[data-settings-column]") ??
        root.querySelector("[data-sheet]") ??
        root
      ).getBoundingClientRect();
      const primaries = [...root.querySelectorAll('[data-variant="primary"]')].filter((e) => e.getBoundingClientRect().width > 0).length;
      const mapRow = (el) => {
        const rb = el.getBoundingClientRect();
        const typeEl = el.querySelector("[data-account-type]");
        const tb = typeEl?.getBoundingClientRect();
        const mainEl = el.querySelector("[data-account-main]");
        const mb = mainEl?.getBoundingClientRect();
        const rotEl = el.querySelector("[data-account-rotation]");
        const rotB = rotEl?.getBoundingClientRect();
        const actions = el.querySelector("[data-account-actions]");
        const ab = actions?.getBoundingClientRect();
        const handle = el.querySelector("[data-drag-handle]");
        const hb = handle?.getBoundingClientRect();
        const nameBtn = el.querySelector('button[title*="rename account"]');
        const menuBtn = el.querySelector('[data-testid^="actions-account-"]');
        const mid = (box) => (box ? +((box.top + box.bottom) / 2).toFixed(1) : null);
        return {
          id: el.getAttribute("data-account-row"),
          provider: el.getAttribute("data-provider"),
          type: typeEl?.getAttribute("data-account-type") ?? null,
          typeLeft: tb ? Math.round(tb.left) : null,
          handleToTypeGap: hb && tb ? +(tb.left - hb.right).toFixed(1) : null,
          typeWidth: tb ? +tb.width.toFixed(1) : null,
          mainLeft: mb ? +mb.left.toFixed(1) : null,
          typeToMainGap: tb && mb ? +(mb.left - tb.right).toFixed(1) : null,
          rotationLeft: rotB && rotB.width > 0 ? Math.round(rotB.left) : null,
          rowTop: Math.round(rb.top),
          rowBottom: Math.round(rb.bottom),
          rowMid: mid(rb),
          handleMid: mid(hb),
          typeMid: mid(tb),
          mainMid: mid(mb),
          rotationMid: rotB && rotB.width > 0 ? mid(rotB) : null,
          actionsTop: ab ? Math.round(ab.top) : null,
          actionsBottom: ab ? Math.round(ab.bottom) : null,
          actionsMid: mid(ab),
          actionsRight: ab ? Math.round(ab.right) : null,
          handleRoleDesc: handle?.getAttribute("aria-roledescription") ?? null,
          handleHeight: hb ? Math.round(hb.height) : null,
          nameFontSize: nameBtn ? getComputedStyle(nameBtn).fontSize : null,
          menuHeight: menuBtn ? Math.round(menuBtn.getBoundingClientRect().height) : null,
        };
      };
      const allAccountRows = [...root.querySelectorAll("[data-account-list] [data-account-row]")].map(mapRow);
      const rows = allAccountRows.filter((r) => r.provider === "claude");
      const codexRows = allAccountRows.filter((r) => r.provider === "codex");
      const agyRows = allAccountRows.filter((r) => r.provider === "agy");
      const sections = [...root.querySelectorAll("[data-provider-section]")].map((el) => el.getAttribute("data-provider-section"));
      const pageHeaderEl = root.querySelector("[data-agents-header]");
      const pageHeader = pageHeaderEl
        ? (() => {
            const hBox = pageHeaderEl.getBoundingClientRect();
            const headingEl = pageHeaderEl.querySelector("h2");
            const headingBox = headingEl?.getBoundingClientRect() ?? null;
            const addBtn = pageHeaderEl.querySelector('[data-add-entry][data-variant="primary"]');
            const addBox = addBtn?.getBoundingClientRect() ?? null;
            return {
              countText: pageHeaderEl.querySelector("[data-accounts-count]")?.textContent?.trim() ?? null,
              warn: Boolean(pageHeaderEl.querySelector('[data-signal="warn"]')),
              failed: Boolean(pageHeaderEl.querySelector('[data-signal="failed"]')),
              addPrimary: addBtn !== null,
              headingSize: headingEl ? getComputedStyle(headingEl).fontSize : null,
              addRightGap: addBox ? Math.round(hBox.right - addBox.right) : null,
              addSameTopRow: Boolean(addBox && headingBox && Math.abs(addBox.top - headingBox.top) <= 12),
              addRightOfHeading: Boolean(addBox && headingBox && addBox.left >= headingBox.right - 1),
            };
          })()
        : null;
      const defaultRows = [...root.querySelectorAll("[data-default-row]")].map((row) => ({
        provider: row.getAttribute("data-default-row"),
        hasSelect: Boolean(row.querySelector("[data-default-select] button")),
        labelFontSize: row.querySelector("[data-default-label]") ? getComputedStyle(row.querySelector("[data-default-label]")).fontSize : null,
      }));
      const legacyTabs = root.querySelectorAll('[role="tablist"], [role="tab"]').length;
      const limitLogs = root.querySelectorAll("[data-limit-log]").length;
      const limitLogScope = root.querySelector("[data-limit-log] [data-label]")?.textContent?.trim() ?? null;
      const acpCards = root.querySelectorAll('[data-provider-section="acp"] [data-acp-card]').length;
      const sectionHeaders = [...root.querySelectorAll("[data-provider-header]")].map((h) => ({
        id: h.getAttribute("data-provider-header"),
        warn: Boolean(h.querySelector('[data-signal="warn"]')),
        failed: Boolean(h.querySelector('[data-signal="failed"]')),
        headingSize: h.querySelector("h2") ? getComputedStyle(h.querySelector("h2")).fontSize : null,
      }));
      const inlineCompact = root.querySelectorAll("[data-compact-toggle], [data-compact-trigger], [data-compact-window]").length;
      const localSignedOut = Boolean(root.querySelector('[data-local-signed-out][data-signal="warn"]'));
      const quotaWarn = Boolean(
        [...root.querySelectorAll('[data-account-row] [data-signal="warn"]')].find((el) => /weekly limit/i.test(el.textContent ?? "")),
      );
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        primaries,
        sections,
        pageHeader,
        defaultRows,
        legacyTabs,
        limitLogs,
        limitLogScope,
        acpCards,
        sectionHeaders,
        allAccountRows,
        rows,
        codexRows,
        agyRows,
        inlineCompact,
        localSignedOut,
        quotaWarn,
      };
    });
    return { ...details, ...visuals };
  };

  const initial = await measureVisuals();
  await snap(page, { path: `${out}/accounts-${theme}-${view.name}.png`, animations: "disabled" });

  // Verify two-step `+ add` modal across all 8 types:
  // - Step 1 lists Claude (local/oauth/env), Antigravity (local/native), Codex (local/env), and ACP
  // - Already-added local logins (Claude & Codex) are disabled with data-already-added=true
  // - Each enabled account Step 2 opens with a back button and exactly 1 visible primary button (V10)
  // - Picking ACP hands off cleanly to AgentDialog with focus inside AgentDialog (not stolen back to `+ add`)
  // - Escape closes both AgentDialog and AddAccountModal cleanly.
  await page.locator("[data-fixture-root] button[data-add-entry]").click();
  await page.waitForSelector('[data-add-modal-step="pick"]');
  const step1Types = await page.evaluate(() =>
    [...document.querySelectorAll("[data-add-type]")].map((b) => b.getAttribute("data-add-type")),
  );
  const step1DisabledLocals = await page.evaluate(() =>
    [...document.querySelectorAll('[data-add-type][data-already-added="true"]')].map((b) => ({
      type: b.getAttribute("data-add-type"),
      disabled: b.disabled === true,
    })),
  );
  const step2Checks = {};
  for (const type of ["claude-oauth", "claude-env", "agy-local", "agy-native", "codex-env"]) {
    await page.locator(`[data-add-type="${type}"]`).click();
    await page.waitForSelector(`[data-add-modal-step="${type}"]`);
    step2Checks[type] = await page.evaluate(() => ({
      hasBack: Boolean(document.querySelector("[data-add-back]")),
      dialogPrimaries: [...document.querySelectorAll('[role="dialog"] [data-variant="primary"]')].filter(
        (e) => e.getBoundingClientRect().width > 0,
      ).length,
    }));
    await page.locator("[data-add-back]").click();
    await page.waitForSelector('[data-add-modal-step="pick"]');
  }
  await page.locator('[data-add-type="acp"]').click();
  await page.waitForSelector('[role="dialog"] [data-acp-choice]');
  await page.waitForTimeout(120);
  const acpHandoff = await page.evaluate(() => {
    const acpDialog = document.querySelector('[role="dialog"] [data-acp-choice]')?.closest('[role="dialog"]') ?? null;
    const firstPreset = acpDialog?.querySelector("[data-acp-choice]") ?? null;
    const active = document.activeElement;
    return {
      addModalClosed: !document.querySelector("[data-add-modal-step]"),
      acpDialogOpen: Boolean(acpDialog),
      firstPresetId: firstPreset?.getAttribute("data-acp-choice") ?? null,
      focusOnFirstPreset: Boolean(firstPreset && active === firstPreset),
      activeElement: active
        ? `${active.tagName.toLowerCase()}${active.getAttribute("data-acp-choice") ? `[data-acp-choice=${active.getAttribute("data-acp-choice")}]` : active.getAttribute("data-add-entry") !== null ? "[data-add-entry]" : active.getAttribute("aria-label") ? `[aria-label=${active.getAttribute("aria-label")}]` : ""}`
        : null,
    };
  });
  await page.keyboard.press("Escape");
  await page.waitForTimeout(100);
  const acpAfterClose = await page.evaluate(() => {
    const active = document.activeElement;
    const addBtn = document.querySelector("[data-fixture-root] button[data-add-entry]");
    return {
      acpClosed: !document.querySelector('[role="dialog"]'),
      focusReturnedToAdd: Boolean(addBtn && active === addBtn),
      activeAfterClose: active
        ? `${active.tagName.toLowerCase()}${active.getAttribute("data-add-entry") !== null ? "[data-add-entry]" : ""}`
        : null,
    };
  });

  await page.locator("[data-fixture-root] button[data-add-entry]").click();
  await page.waitForSelector('[data-add-modal-step="pick"]');
  await page.keyboard.press("Escape");
  await page.waitForTimeout(100);
  const modalClosed = await page.evaluate(() => !document.querySelector("[data-add-modal-step]"));
  const addModalCheck = { step1Types, step1DisabledLocals, step2Checks, acpHandoff, ...acpAfterClose, modalClosed };

  // Desktop hover check: clickable controls respond on hover (rename button
  // underlines, action button paints hover), while non-clickable row background
  // stays unwashed (docs/ui-spec.md §3).
  let hover = null;
  if (view.name === "desktop") {
    const firstRow = page.locator("[data-fixture-root] [data-account-list] [data-account-row]").nth(1);
    const rowBgBefore = await firstRow.evaluate((el) => getComputedStyle(el).backgroundColor);
    const box = await firstRow.boundingBox();
    if (box) await page.mouse.move(box.x + box.width * 0.5, box.y + 10);
    await page.waitForTimeout(80);
    const rowBgHovered = await firstRow.evaluate((el) => getComputedStyle(el).backgroundColor);
    const nameBtn = firstRow.locator('button[title*="rename account"]').first();
    await nameBtn.hover();
    await page.waitForTimeout(80);
    const nameUnderline = await nameBtn.evaluate((el) => getComputedStyle(el).textDecorationLine);
    const actionBtn = firstRow.locator('[data-account-actions] button[data-variant="ghost"]').first();
    const actionBgBefore = await actionBtn.evaluate((el) => getComputedStyle(el).backgroundColor);
    await actionBtn.hover();
    await page.waitForTimeout(80);
    const actionBgAfter = await actionBtn.evaluate((el) => getComputedStyle(el).backgroundColor);
    hover = {
      rowUnwashed: rowBgHovered === rowBgBefore,
      nameUnderlined: nameUnderline.includes("underline"),
      actionChanged: actionBgAfter !== actionBgBefore,
    };
    await page.mouse.move(0, 0);
  }

  // Helper: open a Claude account's Advanced settings modal via its `⋯` menu.
  const openAdvancedModal = async (accountId) => {
    await page.locator(`[data-testid="actions-account-${accountId}"]`).click();
    await page.locator(`[data-testid="advanced-${accountId}"]`).click();
    await page.waitForSelector(`[data-account-advanced="${accountId}"]`);
    await page.waitForTimeout(80);
  };
  const closeAdvancedModal = async () => {
    await page.keyboard.press("Escape");
    await page.waitForTimeout(80);
    if (await page.locator("[data-account-advanced]").count()) {
      await page.keyboard.press("Escape");
      await page.waitForTimeout(80);
    }
  };

  // Inspect the Advanced settings modal across every Claude account row.
  const modalFields = [];
  const snappedStates = new Set();
  for (const claudeRow of initial.rows) {
    await openAdvancedModal(claudeRow.id);
    const info = await page.evaluate((id) => {
      const dialog = document.querySelector(`[data-account-advanced="${id}"]`)?.closest('[role="dialog"]');
      const el = document.querySelector(`[data-account-advanced="${id}"] [data-compact-window]`);
      const input = el?.querySelector("input");
      const dialogBox = dialog?.getBoundingClientRect();
      const box = el?.getBoundingClientRect();
      const inputStyle = input ? getComputedStyle(input) : null;
      const dialogPrimaries = dialog
        ? [...dialog.querySelectorAll('[data-variant="primary"]')].filter((e) => e.getBoundingClientRect().width > 0).length
        : 0;
      return {
        id,
        state: el?.getAttribute("data-compact-window") ?? null,
        text: (el?.textContent ?? "").trim(),
        value: input?.value ?? null,
        disabled: input?.disabled ?? null,
        inputHeight: input ? Math.round(input.getBoundingClientRect().height) : null,
        inputFontSize: inputStyle?.fontSize ?? null,
        inside: Boolean(box && dialogBox && box.left >= dialogBox.left - 0.5 && box.right <= dialogBox.right + 0.5),
        dialogPrimaries,
      };
    }, claudeRow.id);
    modalFields.push(info);
    if ((info.state === "set" || info.state === "block") && !snappedStates.has(info.state)) {
      snappedStates.add(info.state);
      await snap(page.locator(`[data-account-advanced="${claudeRow.id}"]`).locator("xpath=ancestor::*[@role='dialog']"), {
        path: `${out}/accounts-${info.state}-${theme}-${view.name}.png`,
        animations: "disabled",
      });
    }
    await closeAdvancedModal();
  }

  // Expand the shared limit log and verify its events and visual compliance.
  const limitBtn = page.locator("[data-fixture-root] [data-limit-log] button[aria-expanded]").first();
  let limitLogCount = 0;
  let limitLogVisual = null;
  if (await limitBtn.count()) {
    await limitBtn.click();
    await page.waitForSelector("[data-fixture-root] [data-limit-log] pre");
    await page.waitForTimeout(120);
    await fitHeight();
    limitLogCount = await page.locator("[data-fixture-root] [data-limit-log] li").count();
    limitLogVisual = await measureVisuals();
  }
  results.push({ mode: "accounts", theme, viewport: view.name, initial, modalFields, limitLogCount, hover, addModalCheck });

  // The states typing brings inside the Advanced settings modal: invalid draft,
  // saving a window, clearing an overridden window, and old-device refusal.
  const typedStates = {};
  const firstClaudeId = initial.rows[1]?.id;
  const spareClaudeId = initial.rows[5]?.id;
  if (firstClaudeId) {
    await openAdvancedModal(firstClaudeId);
    const dialog = page.locator(`[data-account-advanced="${firstClaudeId}"]`).locator("xpath=ancestor::*[@role='dialog']");
    const box = page.locator(`[data-account-advanced="${firstClaudeId}"] [data-compact-window] input`);
    await box.fill("50k");
    await page.waitForSelector(`[data-account-advanced="${firstClaudeId}"] [role=status] [data-signal="warn"]`);
    typedStates.warn = await box.evaluate((el) => ({
      invalid: el.getAttribute("aria-invalid"),
      hint: (el.getAttribute("aria-describedby") ?? "")
        .split(" ")
        .map((id) => document.getElementById(id)?.textContent ?? "")
        .join(" "),
    }));
    await snap(dialog, { path: `${out}/accounts-warn-${theme}-${view.name}.png`, animations: "disabled" });
    await box.press("Escape");
    await box.fill("600k");
    await box.press("Enter");
    await page.waitForSelector(`[data-account-advanced="${firstClaudeId}"] [role=status] [data-signal="ok"]`);
    typedStates.saved = await page.locator(`[data-account-advanced="${firstClaudeId}"] [role=status] [data-signal="ok"]`).first().innerText();
    await snap(dialog, { path: `${out}/accounts-saved-${theme}-${view.name}.png`, animations: "disabled" });
    await closeAdvancedModal();
  }
  if (spareClaudeId) {
    await openAdvancedModal(spareClaudeId);
    const dialog = page.locator(`[data-account-advanced="${spareClaudeId}"]`).locator("xpath=ancestor::*[@role='dialog']");
    const clearBtn = page.locator(`[data-account-advanced="${spareClaudeId}"] [data-compact-window="block"] button`);
    if (await clearBtn.count()) {
      await clearBtn.click();
      await page.locator(`[data-account-advanced="${spareClaudeId}"] [role=status] [data-signal="ok"]`).waitFor();
      typedStates.cleared = await page.locator(`[data-account-advanced="${spareClaudeId}"] [role=status] [data-signal="ok"]`).innerText();
      typedStates.clearedFocus = await page.evaluate(() => document.activeElement?.id ?? "");
      await snap(dialog, { path: `${out}/accounts-cleared-${theme}-${view.name}.png`, animations: "disabled" });
    }
    await closeAdvancedModal();
  }
  if (firstClaudeId) {
    await page.goto(`${base}ui-audit/index.html?fixture=accounts&theme=${theme}&server=old`);
    await page.evaluate(() => document.fonts.ready);
    await openAdvancedModal(firstClaudeId);
    const dialog = page.locator(`[data-account-advanced="${firstClaudeId}"]`).locator("xpath=ancestor::*[@role='dialog']");
    const oldBox = page.locator(`[data-account-advanced="${firstClaudeId}"] [data-compact-window] input`);
    await oldBox.waitFor();
    await oldBox.fill("500k");
    await oldBox.press("Enter");
    await page.waitForSelector(`[data-account-advanced="${firstClaudeId}"] [role=status] [data-signal="failed"]`);
    typedStates.error = await page.locator(`[data-account-advanced="${firstClaudeId}"] [role=status] [data-signal="failed"]`).first().innerText();
    await snap(dialog, { path: `${out}/accounts-error-${theme}-${view.name}.png`, animations: "disabled" });
    await closeAdvancedModal();
  }
  results.push({ mode: "accounts-typed", theme, viewport: view.name, ...typedStates });

  // Signed-out local account row check: verify a stored `kind === "local"` row
  // surfaces its warn notice (`data-local-signed-out`) cleanly inside the unified list.
  await page.goto(`${base}ui-audit/index.html?fixture=accounts&local=signed-out&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector('[data-account-row="a0000000-0000-4000-8000-000000000000"] [data-local-signed-out="claude"][data-signal="warn"]');
  await fitHeight();
  const signedOutLocalVisual = await measureVisuals();
  await snap(page.locator('[data-account-row="a0000000-0000-4000-8000-000000000000"]'), {
    path: `${out}/accounts-local-signed-out-${theme}-${view.name}.png`,
    animations: "disabled",
  });
  results.push({ mode: "accounts-local-signed-out", theme, viewport: view.name, ...signedOutLocalVisual });

  // Session header check: shared RestChip keeps its compact 18px height aligned
  // with the adjacent SessionAccountBadge trigger (bound account + local login).
  await page.goto(`${base}ui-audit/index.html?fixture=accounts&view=session-header&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-session-header-row='bound'] [data-signal='warn']");
  await page.waitForSelector("[data-session-header-row='local'] [data-signal='failed']");
  await page.waitForTimeout(100);
  const sessionHeader = await page.evaluate(() => {
    const rows = [...document.querySelectorAll("[data-session-header-row]")].map((row) => {
      const trigger = row.querySelector("button");
      const chip = row.querySelector("span[data-signal]");
      return {
        kind: row.getAttribute("data-session-header-row"),
        triggerH: trigger ? +trigger.getBoundingClientRect().height.toFixed(1) : null,
        chipH: chip ? +chip.getBoundingClientRect().height.toFixed(1) : null,
        signal: chip?.getAttribute("data-signal") ?? null,
      };
    });
    return {
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      rows,
    };
  });
  await snap(page.locator("[data-session-header-audit]"), {
    path: `${out}/accounts-session-header-${theme}-${view.name}.png`,
    animations: "disabled",
  });
  results.push({ mode: "accounts-session-header", theme, viewport: view.name, ...sessionHeader });

  for (const [label, snapData] of [
    ["initial", initial],
    ["local-signed-out", signedOutLocalVisual],
    ...(limitLogVisual ? [["limit-log", limitLogVisual]] : []),
  ]) {
    if (snapData.overflow.doc > snapData.overflow.win + 1) fail(`accounts.${label}.overflow`, snapData.overflow, "no horizontal overflow");
    if (snapData.invalidRadiusShadow.length) fail(`accounts.${label}.radius-shadow`, snapData.invalidRadiusShadow.slice(0, 5), "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    if (snapData.invalidBorderW.length) fail(`accounts.${label}.border-width`, snapData.invalidBorderW.slice(0, 5), "V3: 1px borders (2px only for signals)");
    if (snapData.invalidColor.length) fail(`accounts.${label}.color`, snapData.invalidColor.slice(0, 5), "V4/V5: non-gray colour only inside signal markers");
    if (snapData.primaries > 1) fail(`accounts.${label}.primary-count`, snapData.primaries, "V10: at most 1 visible primary button");
  }
  if (!signedOutLocalVisual.localSignedOut) {
    fail("accounts.local-signed-out", signedOutLocalVisual.localSignedOut, "signed-out local account row shows data-local-signed-out with data-signal=warn");
  }
  if (
    initial.sections.join(",") !== "accounts,acp,chat" ||
    initial.defaultRows.map((d) => d.provider).join(",") !== "claude,codex,agy" ||
    initial.defaultRows.some((d) => !d.hasSelect) ||
    initial.legacyTabs !== 0
  ) {
    fail(
      "accounts.unified-page",
      { sections: initial.sections, defaultRows: initial.defaultRows, legacyTabs: initial.legacyTabs },
      "unified accounts section (with claude, codex & agy default selects), acp, chat on one page with 0 legacy tabs",
    );
  }
  if (
    !initial.pageHeader ||
    initial.pageHeader.countText !== "11 accounts" ||
    !initial.pageHeader.warn ||
    !initial.pageHeader.failed ||
    !initial.pageHeader.addPrimary ||
    initial.pageHeader.headingSize !== "14px"
  ) {
    fail("accounts.page-header-signals", initial.pageHeader, "14px header with 11 accounts count, red + amber signals, and sole primary + add button");
  }
  if (
    !initial.pageHeader?.addSameTopRow ||
    !initial.pageHeader?.addRightOfHeading ||
    (initial.pageHeader?.addRightGap ?? 999) > 16
  ) {
    fail("accounts.page-header-alignment", initial.pageHeader, "+ add button sits flush right on row 1 beside the heading on desktop and mobile");
  }
  if (initial.limitLogs !== 1 || !initial.limitLogScope) {
    fail("accounts.single-limit-log", { limitLogs: initial.limitLogs, scope: initial.limitLogScope }, "one shared CLI limit log with a scope title");
  }
  if (initial.allAccountRows.length !== 11 || initial.rows.length !== 7 || initial.codexRows.length !== 3 || initial.agyRows.length !== 1) {
    fail("accounts.row-count", { total: initial.allAccountRows.length, claude: initial.rows.length, codex: initial.codexRows.length, agy: initial.agyRows.length }, "11 accounts in one unified list (7 Claude incl. local + 3 Codex incl. local + 1 Antigravity)");
  }
  if (initial.allAccountRows.some((r) => !r.type || !r.handleRoleDesc)) {
    fail("accounts.type-and-handles", initial.allAccountRows, "every row renders a leading type column and sortable drag handle");
  }
  if (initial.acpCards !== 3) fail("accounts.acp-card-count", initial.acpCards, "3 synthetic ACP cards");
  const step2Ok = ["claude-oauth", "claude-env", "agy-local", "agy-native", "codex-env"].every(
    (type) => addModalCheck.step2Checks?.[type]?.hasBack && addModalCheck.step2Checks?.[type]?.dialogPrimaries === 1,
  );
  const disabledLocalsOk =
    addModalCheck.step1DisabledLocals.length === 2 &&
    addModalCheck.step1DisabledLocals.every((item) => item.disabled) &&
    addModalCheck.step1DisabledLocals.map((item) => item.type).join(",") === "claude-local,codex-local";
  if (
    addModalCheck.step1Types.join(",") !== "claude-local,claude-oauth,claude-env,agy-local,agy-native,codex-local,codex-env,acp" ||
    !disabledLocalsOk ||
    !step2Ok ||
    !addModalCheck.acpHandoff?.addModalClosed ||
    !addModalCheck.acpHandoff?.acpDialogOpen ||
    !addModalCheck.acpClosed ||
    !addModalCheck.modalClosed
  ) {
    fail(
      "accounts.add-modal",
      addModalCheck,
      "two-step + add modal lists all 8 types (Claude 3, Antigravity 2, Codex 2, ACP), disables existing local logins, opens Step 2 for every enabled type (with back button & 1 primary) and ACP AgentDialog, and closes cleanly on Escape",
    );
  }
  if (!addModalCheck.acpHandoff?.focusOnFirstPreset || !addModalCheck.focusReturnedToAdd) {
    fail(
      "accounts.add-modal-acp-focus",
      {
        acpHandoff: addModalCheck.acpHandoff,
        focusReturnedToAdd: addModalCheck.focusReturnedToAdd,
        activeAfterClose: addModalCheck.activeAfterClose,
      },
      "picking ACP agent focuses the first preset inside AgentDialog, and closing returns focus to the + add button",
    );
  }
  const [acpSecH, chatSecH] = initial.sectionHeaders;
  if (
    !acpSecH?.failed ||
    acpSecH?.warn ||
    initial.sectionHeaders.length !== 2 ||
    chatSecH?.warn ||
    chatSecH?.failed ||
    initial.sectionHeaders.some((h) => h.headingSize !== "14px")
  ) {
    fail("accounts.section-headers", initial.sectionHeaders, "14px ACP (red signal) and Instant chat (clean) headers below the unified list");
  }
  if (
    initial.allAccountRows.some((r) => r.nameFontSize !== "13px") ||
    initial.defaultRows.some((d) => d.labelFontSize !== "13px")
  ) {
    fail(
      "accounts.label-font-size",
      { rows: initial.allAccountRows.map((r) => r.nameFontSize), defaults: initial.defaultRows.map((d) => d.labelFontSize) },
      "13px settings label scale (docs/ui-spec.md §3)",
    );
  }
  if (
    view.name === "mobile" &&
    initial.allAccountRows.some((r) => (r.menuHeight ?? 0) < 36 || (r.handleHeight ?? 0) < 36)
  ) {
    fail(
      "accounts.mobile-touch",
      { menus: initial.allAccountRows.map((r) => r.menuHeight), handles: initial.allAccountRows.map((r) => r.handleHeight) },
      ">= 36px touch targets for row menu button and drag handle on phones",
    );
  }
  if (view.name === "mobile") {
    const mobileHeaderMisaligned = initial.allAccountRows.filter(
      (r) =>
        r.handleMid === null ||
        r.typeMid === null ||
        r.actionsMid === null ||
        Math.abs(r.handleMid - r.actionsMid) > 1.5 ||
        Math.abs(r.typeMid - r.actionsMid) > 1.5,
    );
    if (mobileHeaderMisaligned.length) {
      fail("accounts.mobile-header-alignment", mobileHeaderMisaligned, "mobile row header centers handle, provider/kind, and actions on one midline");
    }
  }
  if (view.name === "desktop") {
    const allCliRows = initial.allAccountRows;
    const misaligned = allCliRows.filter((r) => {
      if (r.rowMid === null || r.handleMid === null || r.typeMid === null || r.mainMid === null || r.actionsMid === null) return true;
      if (r.actionsTop === null || r.actionsBottom === null || r.actionsTop < r.rowTop || r.actionsBottom > r.rowBottom) return true;
      const mids = [r.handleMid, r.typeMid, r.mainMid, r.actionsMid, ...(r.rotationMid !== null ? [r.rotationMid] : [])];
      return mids.some((m) => Math.abs(m - r.rowMid) > 1.5);
    });
    if (misaligned.length) fail("accounts.desktop-alignment", misaligned, "all desktop row columns stay on a single row and vertically center on one midline");
    const typeLefts = new Set(allCliRows.map((r) => r.typeLeft));
    if (typeLefts.size > 1) fail("accounts.desktop-type-column", [...typeLefts], "every row's leading type column aligns vertically");
    const badHandleGaps = allCliRows.filter((r) => r.handleToTypeGap === null || Math.abs(r.handleToTypeGap - 12) > 1);
    if (badHandleGaps.length) {
      fail(
        "accounts.desktop-handle-gap",
        badHandleGaps.map((r) => ({ id: r.id, gap: r.handleToTypeGap })),
        "12px ± 1px gap between the drag handle and the type column on desktop",
      );
    }
    const badTypeWidths = allCliRows.filter((r) => r.typeWidth === null || Math.abs(r.typeWidth - 136) > 1);
    if (badTypeWidths.length) {
      fail(
        "accounts.desktop-type-width",
        badTypeWidths.map((r) => ({ id: r.id, typeWidth: r.typeWidth })),
        "every desktop row's type column stays fixed at 8.5rem (136px ± 1px)",
      );
    }
    const badTypeGaps = allCliRows.filter((r) => r.typeToMainGap === null || Math.abs(r.typeToMainGap - 12) > 1);
    if (badTypeGaps.length) {
      fail(
        "accounts.desktop-type-gap",
        badTypeGaps.map((r) => ({ id: r.id, gap: r.typeToMainGap })),
        "12px ± 1px gap between the fixed type column and the main column on desktop",
      );
    }
    const mainLefts = allCliRows.map((r) => r.mainLeft).filter((v) => v !== null);
    if (mainLefts.length !== allCliRows.length || Math.max(...mainLefts) - Math.min(...mainLefts) > 1) {
      fail("accounts.desktop-main-column", mainLefts, "every desktop row's main column shares the same left edge (spread <= 1px)");
    }
    const rotLefts = new Set(allCliRows.map((r) => r.rotationLeft));
    if (rotLefts.size > 1) fail("accounts.desktop-rotation-column", [...rotLefts], "every row's auto-rotation column (including Codex dash) aligns vertically");
    const rights = new Set(allCliRows.map((r) => r.actionsRight));
    if (rights.size > 1) fail("accounts.desktop-right-edge", [...rights], "every row's actions rail shares one right edge");
    if (!hover || !hover.rowUnwashed || !hover.nameUnderlined || !hover.actionChanged) {
      fail("accounts.hover", hover, "clickable controls respond on hover while non-clickable row stays unwashed");
    }
  }
  if (sessionHeader.overflow.doc > sessionHeader.overflow.win + 1) fail("accounts.session-header.overflow", sessionHeader.overflow, "no horizontal overflow");
  const wantTriggerH = view.name === "mobile" ? 36 : 18;
  for (const row of sessionHeader.rows) {
    if (row.triggerH !== wantTriggerH || row.chipH !== 18) {
      fail("accounts.session-header.rest-chip-height", row, `RestChip keeps compact 18px height while clickable SessionAccountBadge trigger measures ${wantTriggerH}px`);
    }
  }
  if (initial.inlineCompact !== 0) fail("accounts.no-inline-compact", initial.inlineCompact, "no inline auto-compact buttons or editors in account rows");
  if (!initial.quotaWarn) fail("accounts.quota-alert", initial.quotaWarn, "weekly limit alert is shown with data-signal=warn");
  if (limitLogCount < 3) fail("accounts.limit-log", limitLogCount, "expanding limit log reveals >= 3 synthetic entries");

  const states = modalFields.map((f) => f.state);
  if (states.join(",") !== "default,default,set,block,set,block,default") {
    fail("accounts.fields", states, "Advanced modal shows each Claude account's auto-compact state: default (local), default, set, block, set, block, default");
  }
  const [, plain, team, relay, gateway, spare, sandbox] = modalFields;
  if (spare && !(spare.disabled && spare.value === "500k" && /saved but not used/.test(spare.text))) fail("accounts.overridden", spare, "a window the block overrides is shown, as not in use");
  if (typedStates.warn?.invalid !== "true" || !/from 100k to 1M tokens/.test(typedStates.warn?.hint ?? "")) fail("accounts.warn", typedStates.warn, "50k: aria-invalid and the range, in the line the box points at");
  if (!/^saved: new sessions use it at once/.test(typedStates.saved ?? "")) fail("accounts.saved", typedStates.saved, "a live note says when the window takes effect");
  if (!/too old for this setting/.test(typedStates.error ?? "")) fail("accounts.old-device", typedStates.error, "a device too old for the setting is said, not claimed saved");
  if (!/^cleared: .* still applies$/.test(typedStates.cleared ?? "")) fail("accounts.cleared", typedStates.cleared, "clearing an overridden window says the block still applies");
  if (!/-hint$/.test(typedStates.clearedFocus ?? "")) fail("accounts.cleared-focus", typedStates.clearedFocus, "focus on the line below the box after the clear button goes");
  if (team && !/compacts at about 467,000 tokens/.test(team.text)) fail("accounts.estimate", team.text, "a 500k window says it compacts at about 467,000 tokens");
  if (relay && !(relay.disabled && /CLAUDE_CODE_AUTO_COMPACT_WINDOW/.test(relay.text))) fail("accounts.block-owned", relay, "greyed out, naming the block's variable");
  if (gateway && !/CLAUDE_CODE_MAX_CONTEXT_TOKENS/.test(gateway.text)) fail("accounts.capped", gateway.text, "says the declared context window caps it");
  for (const field of modalFields) {
    if (!field.inside) fail("accounts.field-width", field, "the field wraps within the dialog width");
    if (field.dialogPrimaries > 1) fail("accounts.modal-primary-count", field, "V10: at most 1 visible primary button in Advanced modal");
    const height = view.name === "mobile" ? 40 : 32;
    if (field.inputHeight !== height) fail("accounts.input-height", field, `a ${height}px form input`);
    if (view.name === "mobile" && field.inputFontSize !== "16px") fail("accounts.input-font", field, "16px on a phone, so iOS does not zoom");
  }
  if (plain && plain.value !== "") fail("accounts.default-empty", plain, "an account with no window shows an empty box");
  if (sandbox && sandbox.value !== "") fail("accounts.sandbox-empty", sandbox, "sandbox account with no window shows an empty box");
  await page.close();
}

  return { auditSettings, auditDevices, auditAgents, auditQuota, auditAccounts, auditVoice };
}
