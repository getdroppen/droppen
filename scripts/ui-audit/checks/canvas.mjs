import { elevationTokens, inspectVisualInvariants, RULES } from "../lib/invariants.mjs";

/** The desktop widths the canvas is measured at, besides the run's own 1440. */
const WIDTHS = [1225, 1280, 1440];
const INSET = 8;
const CORNER = 6;
/** Between two panes' canvases: each one's 8px, and the 1px seam you can grab. */
const GUTTER = INSET + 1 + INSET;

// Runs in the page: every canvas and what it sits in, read from computed styles and boxes.
function measureCanvas() {
  const all = (selector, scope = document) => [...scope.querySelectorAll(selector)];
  const box = (el) => {
    const r = el.getBoundingClientRect();
    return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
  };
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const probe = document.body.appendChild(document.createElement("span"));
  const color = (name) => {
    probe.style.color = `var(--color-${name})`;
    return getComputedStyle(probe).color;
  };
  const tokens = { bg: color("bg"), app: color("app"), ring: color("border-strong") };
  probe.remove();
  /** The first painted background behind `el`: what shows in a canvas's gap. */
  const behind = (el) => {
    for (let n = el.parentElement; n; n = n.parentElement) {
      const bg = getComputedStyle(n).backgroundColor;
      if (bg && bg !== "transparent" && !/rgba\([^)]*,\s*0\)$/.test(bg)) return bg;
    }
    return null;
  };
  const canvases = all("[data-canvas]").filter(visible).map((el) => {
    const s = getComputedStyle(el);
    const prev = el.previousElementSibling && visible(el.previousElementSibling) ? box(el.previousElementSibling) : null;
    const caps = all("[data-input-cap] > span", el).filter(visible).map((span) => ({ text: span.textContent, ...box(span) }));
    const cards = all("[data-user-card]", el).filter(visible).map(box);
    return {
      tag: el.tagName.toLowerCase(),
      pane: el.closest("[data-pane-id]")?.getAttribute("data-pane-id") ?? null,
      box: box(el),
      parent: box(el.parentElement),
      prev,
      margin: [s.marginTop, s.marginRight, s.marginBottom, s.marginLeft],
      radius: [s.borderTopLeftRadius, s.borderTopRightRadius, s.borderBottomRightRadius, s.borderBottomLeftRadius],
      overflow: [s.overflowX, s.overflowY],
      shadow: s.boxShadow,
      background: s.backgroundColor,
      behind: behind(el),
      overflowing: el.scrollWidth > el.clientWidth,
      caps,
      cards,
    };
  });
  const grips = all("aside .cursor-col-resize").filter(visible).map((el) => ({ box: box(el), aside: box(el.parentElement) }));
  const cells = all("[data-pane-id]").filter(visible).map((el) => ({ id: el.getAttribute("data-pane-id"), box: box(el) }));
  /** A pane's state frame or focus corners: on its square cell, outside its canvas, clipped by nothing round. */
  const frame = (el) => {
    const cell = el.closest("[data-pane-id]");
    const clips = [];
    for (let n = el.parentElement; n && n !== cell.parentElement; n = n.parentElement) {
      const s = getComputedStyle(n);
      if (s.overflowX !== "visible" || s.overflowY !== "visible") {
        clips.push({ box: box(n), radius: [s.borderTopLeftRadius, s.borderTopRightRadius, s.borderBottomRightRadius, s.borderBottomLeftRadius] });
      }
    }
    const s = getComputedStyle(el);
    return {
      cell: box(cell),
      box: box(el),
      inCanvas: el.closest("[data-canvas]") !== null,
      radius: [s.borderTopLeftRadius, s.borderTopRightRadius, s.borderBottomRightRadius, s.borderBottomLeftRadius],
      clips,
    };
  };
  const seams = all(".cursor-col-resize, .cursor-row-resize")
    .filter((el) => el.closest("[data-pane-id]") === null && visible(el))
    .map((el) => getComputedStyle(el).backgroundColor);
  return {
    tokens,
    canvases,
    grips,
    cells,
    states: all("[data-pane-state]").filter(visible).map(frame),
    focus: all("[data-pane-focus]").filter(visible).map(frame),
    seams,
    regmarks: all("[data-regmark]").filter(visible).length,
    rail: (() => {
      const rail = document.querySelector("[data-canvas-rail]");
      return rail && visible(rail) ? box(rail) : null;
    })(),
  };
}

/**
 * The canvas a view draws on (fixture `canvas`, `components/panel.tsx`'s
 * `CANVAS`; docs/ui-spec.md §1, §4): on desktop 8px in from the window, the
 * rail, a list panel and the panes beside it, with 6px corners, a 1px
 * `border-strong` ring and the `shadow-panel` elevation, on `app`; edge to
 * edge on a phone. The list's grip is as tall as the canvas, in the gap; a
 * pane's state frame and focus corners sit on its square cell, in the gap,
 * so no round corner cuts them; the seams between panes show nothing at rest
 * and carry no registration marks; the input rail's wide counts (`+99K`
 * centred beside the list, `+1M` and `+10K` from a pane's rail edge) start at
 * least a corner (6px) in and stay off the rows' cards.
 */
export function createCanvasCheck({ base, out, results, failures, snap }) {
  return async function auditCanvas(theme, view, context) {
    const page = await context.newPage();
    const desktop = view.name === "desktop";
    try {
      for (const part of ["list", "list-long", "solo", "split", "split-long"]) {
        const isSplit = part === "split" || part === "split-long";
        if (isSplit && !desktop) continue;
        if (part === "list-long" && desktop) continue;
        for (const width of desktop ? WIDTHS : [view.width]) {
          const scope = { fixture: "canvas", theme, viewport: view.name, part, width };
          const fail = (id, actual, expected) => failures.push({ ...scope, id: `canvas.${part}.${id}`, actual, expected });
          await page.setViewportSize({ width, height: view.height });
          await page.goto(`${base}ui-audit/index.html?fixture=canvas&part=${part}&theme=${theme}`);
          await page.waitForSelector("[data-canvas]");
          if (part !== "solo") await page.waitForSelector("[data-input-cap]");
          if (isSplit) await page.waitForSelector("[data-pane-state]");
          await page.evaluate(() => document.fonts.ready);
          const m = await page.evaluate(measureCanvas);
          const tokens = await elevationTokens(page);
          const visuals = await inspectVisualInvariants(page);
          results.push({ ...scope, ...m, visuals });
          await snap(page, { path: `${out}/canvas-${part}-${width}-${theme}-${view.name}.png` });

          for (const [rule, errors] of Object.entries(visuals)) {
            if (errors.length) fail(rule, errors.slice(0, 3), "V1–5: no visual violations");
          }
          const want = { list: 1, "list-long": 1, solo: 1, split: 3, "split-long": 3 }[part];
          if (m.canvases.length !== want) fail("count", m.canvases.map((c) => c.pane ?? c.tag), `${want} canvas(es) measured`);
          const near = (a, b) => Math.abs(a - b) <= 0.5;
          for (const c of m.canvases) {
            const at = c.pane ?? c.tag;
            if (c.overflowing) fail("overflow", at, "nothing wider than the canvas (scrollWidth <= clientWidth)");
            if (!desktop) {
              if (c.margin.some((v) => v !== "0px") || c.radius.some((v) => v !== "0px") || c.shadow !== "none") {
                fail("phone-flush", { at, margin: c.margin, radius: c.radius, shadow: c.shadow }, "a phone's view edge to edge: no margin, corner or shadow");
              }
              if (!near(c.box.left, c.parent.left) || !near(c.box.right, c.parent.right)) fail("phone-width", { at, box: c.box, parent: c.parent }, "the full width");
              if (c.caps.length > 0 && c.cards.length === 0) fail("cards-count", { at, caps: c.caps.map((cap) => cap.text) }, "the rows' user cards beside each count");
              for (const cap of c.caps) {
                if (cap.left < c.box.left - 0.5 || cap.right > c.box.right + 0.5) fail("count-edge", { at, count: cap.text, left: cap.left, box: c.box }, "the count inside the canvas bounds");
                const firstCard = c.cards[0];
                if (firstCard && firstCard.left - cap.right < 2) {
                  fail("count-card", { at, count: cap.text, right: cap.right, card: firstCard.left, gap: +(firstCard.left - cap.right).toFixed(2) }, "at least 2px gap between the count's right edge and the first user card");
                }
                const hit = c.cards.find((card) => cap.right > card.left - 2 && cap.left < card.right && cap.bottom > card.top && cap.top < card.bottom);
                if (hit) fail("count-card", { at, count: cap.text, right: cap.right, card: hit.left, gap: +(hit.left - cap.right).toFixed(2) }, "the count at least 2px clear of the rows' cards");
              }
              continue;
            }
            if (c.margin.some((v) => v !== `${INSET}px`)) fail("inset", { at, margin: c.margin }, `${INSET}px in on every side`);
            if (c.radius.some((v) => v !== `${CORNER}px`)) fail("corner", { at, radius: c.radius }, `${CORNER}px corners (rounded-lg)`);
            if (c.overflow.some((v) => v !== "hidden")) fail("clip", { at, overflow: c.overflow }, "the canvas clips to its corners");
            if (c.background !== m.tokens.bg) fail("surface", { at, background: c.background }, `the bg surface ${m.tokens.bg}`);
            if (c.behind !== m.tokens.app) fail("gap", { at, behind: c.behind }, `the gap shows the shell's app ${m.tokens.app}`);
            const layers = RULES.parseShadow(c.shadow);
            const rings = layers.filter((l) => !l.inset && l.x === 0 && l.y === 0 && l.blur === 0 && l.spread !== 0);
            if (rings.length !== 1 || rings[0].spread !== 1 || rings[0].color !== m.tokens.ring) {
              fail("ring", { at, shadow: c.shadow }, `one 1px ring of border-strong ${m.tokens.ring}`);
            }
            if (RULES.elevation(c.shadow) !== tokens[2] || tokens[2] === "") fail("shadow", { at, shadow: c.shadow, token: tokens[2] }, "the shadow-panel elevation");
            const top = c.box.top - c.parent.top;
            const right = c.parent.right - c.box.right;
            const bottom = c.parent.bottom - c.box.bottom;
            const left = c.box.left - (c.prev ? c.prev.right : c.parent.left);
            if (![top, right, bottom, left].every((d) => near(d, INSET))) fail("gaps", { at, top, right, bottom, left }, `${INSET}px to the window, the rail, the list and the pane's cell`);
            // No cards, and the count-card test below would pass on nothing.
            if (c.caps.length > 0 && c.cards.length === 0) fail("cards-count", { at, caps: c.caps.map((cap) => cap.text) }, "the rows' user cards beside each count");
            for (const cap of c.caps) {
              const inset = cap.left - c.box.left;
              if (inset < CORNER - 0.5 || cap.right > c.box.right) fail("count-edge", { at, count: cap.text, inset }, `the count >= ${CORNER}px inside the canvas's left edge`);
              const firstCard = c.cards[0];
              if (firstCard && firstCard.left - cap.right < 2) {
                fail("count-card", { at, count: cap.text, right: cap.right, card: firstCard.left, gap: +(firstCard.left - cap.right).toFixed(2) }, "at least 2px gap between the count's right edge and the first user card");
              }
              const hit = c.cards.find((card) => cap.right > card.left - 2 && cap.left < card.right && cap.bottom > card.top && cap.top < card.bottom);
              if (hit) fail("count-card", { at, count: cap.text, right: cap.right, card: hit.left, gap: +(hit.left - cap.right).toFixed(2) }, "the count at least 2px clear of the rows' cards");
            }
          }
          const caps = m.canvases.flatMap((c) => c.caps.map((cap) => cap.text));
          if (part !== "solo" && desktop) {
            const widest = part === "split-long" ? ["+100K", "+999K"] : part === "split" ? ["+1M", "+99K", "+10K"] : ["+99K"];
            if (widest.some((text) => !caps.includes(text))) fail("counts", caps, `the widest counts drawn: ${widest.join(", ")}`);
          }
          if (part === "list-long" && !desktop) {
            if (!caps.includes("+100K")) fail("counts", caps, "the 5-char narrow-viewport count drawn: +100K");
          }
          if (part === "solo" && desktop) {
            const c = m.canvases[0];
            if (!m.rail || !c || !near(c.box.left - m.rail.right, INSET)) fail("beside-rail", { rail: m.rail, canvas: c?.box }, `${INSET}px from the rail`);
          }
          if (part === "list" && desktop) {
            const c = m.canvases[0];
            if (m.grips.length !== 1) fail("grip-count", m.grips.length, "the list's one grip");
            for (const g of m.grips) {
              if (!c || !near(g.box.top, c.box.top) || !near(g.box.bottom, c.box.bottom)) fail("grip-height", { grip: g.box, canvas: c?.box }, "the grip as tall as the canvas");
              if (!c || g.box.left < g.aside.right || g.box.right > c.box.left) fail("grip-gap", { grip: g.box, list: g.aside.right, canvas: c?.box.left }, "the grip in the gap between the list and the canvas");
            }
          }
          if (isSplit) {
            if (m.states.length < 1 || m.focus.length < 1) fail("frames-count", { states: m.states.length, focus: m.focus.length }, "a working pane's frame and the focused pane's corners");
            for (const [kind, frames] of [["state", m.states], ["focus", m.focus]]) {
              for (const f of frames) {
                const onCell = ["left", "top", "right", "bottom"].every((k) => near(f.box[k], f.cell[k]));
                const roundClip = f.clips.some((c) => c.radius.some((r) => r !== "0px"));
                const cut = f.clips.some((c) => f.box.left < c.box.left - 0.5 || f.box.top < c.box.top - 0.5 || f.box.right > c.box.right + 0.5 || f.box.bottom > c.box.bottom + 0.5);
                if (!onCell || f.inCanvas || f.radius.some((r) => r !== "0px") || roundClip || cut) {
                  fail(`${kind}-frame`, f, "on the pane's square cell, outside its canvas, cut by nothing");
                }
              }
            }
            if (m.seams.length < 2 || m.seams.some((bg) => bg !== "rgba(0, 0, 0, 0)")) fail("seams", m.seams, "two seams, nothing drawn at rest");
            if (m.regmarks !== 0) fail("regmarks", m.regmarks, "no registration marks in a split's gaps");
            const boxes = m.canvases.map((c) => c.box);
            const gaps = [];
            for (const a of boxes) {
              for (const b of boxes) {
                const overlapY = a.top < b.bottom && b.top < a.bottom;
                const overlapX = a.left < b.right && b.left < a.right;
                if (overlapY && b.left > a.right) gaps.push(b.left - a.right);
                if (overlapX && b.top > a.bottom) gaps.push(b.top - a.bottom);
              }
            }
            const neighbours = gaps.filter((g) => g < 2 * GUTTER);
            if (neighbours.length < 2 || neighbours.some((g) => !near(g, GUTTER))) fail("pane-gap", gaps, `${GUTTER}px between neighbouring canvases`);
          }
        }
      }
    } finally {
      await page.close();
    }
  };
}
