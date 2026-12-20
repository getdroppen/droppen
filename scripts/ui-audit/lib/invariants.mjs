// Shared Playwright measurement & visual-invariant helpers for ui-audit.

/** Every locale the app ships, used across multilingual UI audit checks. */
export const AUDIT_LANGS = ["en", "zh-CN", "zh-TW", "ja"];

/** Run async tasks with bounded concurrency, waiting for every worker to settle. */
export async function runPool(tasks, limit) {
  let next = 0;
  const errors = [];
  const workers = Array.from({ length: Math.min(limit, tasks.length) }, async () => {
    while (next < tasks.length) {
      const i = next++;
      try {
        await tasks[i]();
      } catch (err) {
        errors.push(err);
      }
    }
  });
  await Promise.all(workers);
  if (errors.length === 1) throw errors[0];
  if (errors.length > 1) throw new AggregateError(errors, `${errors.length} pool tasks failed`);
}

/**
 * The corner ladder in px (docs/ui-spec.md §1, V1): `rounded-xs` 3, `-sm` (and
 * plain `rounded`) 4, `-md`/`-lg` 6, `-xl` and up 8, and the concentric inner
 * corners 5 and 2. A status dot, a radio or a tour tick marked `[data-shape]`
 * is round instead: the element itself, small and round-ended (`ROUND_MAX`).
 */
export const RADIUS_LADDER = [0, 2, 3, 4, 5, 6, 8];

/** How far (px) a measured corner or inset may be off and still count. */
const TOLERANCE = 0.6;

/** The largest `[data-shape]` (its shorter side, px) that may be round instead of on the ladder. */
const ROUND_MAX = 16;

/**
 * V1/V2 as plain functions over computed values. Self-contained (it closes
 * over nothing), so the same source runs in Node for the unit tests and in
 * the page through `page.evaluate`.
 */
export function shapeRules(ladder, tolerance, roundMax) {
  /** Split `value` on `sep` outside parentheses: `rgb(0, 0, 0) 0px 1px, …` keeps its colours whole. */
  const splitTop = (value, sep) => {
    const out = [];
    let depth = 0;
    let cur = "";
    for (const ch of value) {
      if (ch === "(") depth++;
      if (ch === ")") depth--;
      if (sep.test(ch) && depth === 0) {
        if (cur.trim()) out.push(cur.trim());
        cur = "";
      } else cur += ch;
    }
    if (cur.trim()) out.push(cur.trim());
    return out;
  };
  const splitLayers = (value) => splitTop(value, /,/);
  /** The alpha of a computed colour (`rgba(…, a)`, `color(… / a)`, `transparent`). */
  const alpha = (color) => {
    if (!color || color === "transparent") return 0;
    const legacy = /^rgba?\(([^)]*)\)$/.exec(color);
    if (legacy) {
      const parts = legacy[1].split(/[\s,/]+/).filter(Boolean);
      return parts.length > 3 ? Number.parseFloat(parts[3]) : 1;
    }
    const slash = /\/\s*([\d.]+)(%?)\s*\)$/.exec(color);
    if (slash) return Number.parseFloat(slash[1]) / (slash[2] ? 100 : 1);
    return 1;
  };
  /** A computed `box-shadow` as layers; `drop` is elevation, the rest are strokes or nothing. */
  const parseShadow = (value) => {
    if (!value || value === "none") return [];
    return splitLayers(value).map((layer) => {
      const color = /(?:rgba?|oklab|oklch|lab|lch|hsla?|hwb|color)\([^)]*\)|#[0-9a-f]{3,8}\b|\btransparent\b/i.exec(layer)?.[0] ?? "currentcolor";
      const inset = /\binset\b/.test(layer);
      const [x = 0, y = 0, blur = 0, spread = 0] = (layer.replace(color, " ").match(/-?\d*\.?\d+(?:e[+-]?\d+)?(?=px|\b)/gi) ?? []).map(Number);
      const visible = alpha(color) > 0 && (x !== 0 || y !== 0 || blur !== 0 || spread !== 0);
      return { color, inset, x, y, blur, spread, visible, drop: visible && !inset && (blur !== 0 || x !== 0 || y !== 0) };
    });
  };
  /** The drop layers of a shadow, as one comparable string ("" when it has none). */
  const elevation = (value) =>
    parseShadow(value)
      .filter((l) => l.drop)
      .map((l) => `${l.color} ${l.x} ${l.y} ${l.blur} ${l.spread}`)
      .join(" | ");
  /** A shadow is fine with no elevation, or with exactly one token's (`tokens`: their `elevation()`). */
  const shadowProblem = (value, tokens) => {
    const drop = elevation(value);
    return drop === "" || tokens.includes(drop) ? null : "shadow-not-token";
  };
  /** A computed length along an axis `size` px long: `4px`, `0`, `50%`; `null` for anything else (a `calc()` the browser kept). */
  const length = (token, size) => {
    const px = /^(-?\d*\.?\d+(?:e[+-]?\d+)?)px$/i.exec(token);
    if (px) return Number(px[1]);
    const pct = /^(\d*\.?\d+(?:e[+-]?\d+)?)%$/i.exec(token);
    if (pct) return (Number(pct[1]) / 100) * size;
    return token === "0" ? 0 : null;
  };
  /**
   * One corner's radius as written, `[horizontal, vertical]` px: `4px` is both,
   * `4px 6px` is elliptical, a percentage is of the box's width on one axis and
   * its height on the other. `null` when either value is not a px length or a
   * percentage: it is reported, never read as 0.
   */
  const cornerValues = (value, box) => {
    const tokens = splitTop(String(value ?? "0").trim() || "0", /\s/);
    if (tokens.length > 2) return null;
    const [h, v = h] = tokens;
    const x = length(h, box.w);
    const y = length(v, box.h);
    return x === null || y === null ? null : [x, y];
  };
  const onLadder = (r) => ladder.some((step) => Math.abs(step - r) < 0.01);
  /** `null` when a corner is on the ladder on both axes; else why not. */
  const radiusProblem = (value, box) => {
    const values = cornerValues(value, box);
    if (!values) return "radius-unparsed";
    if (values.every(onLadder)) return null;
    return values.some((r) => r > Math.max(...ladder) + 0.01) ? "radius-over-ladder" : "radius-off-ladder";
  };
  /**
   * The four corners (`{ tl, tr, br, bl }`, computed values) as the browser
   * draws them, `[horizontal, vertical]` px each: where two radii along a side
   * add up to more than the side, every radius shrinks by the same factor
   * (CSS Backgrounds, "corner overlap"). `null` when a corner is not parsed.
   */
  const drawnCorners = (corners, box) => {
    const r = {};
    for (const c of ["tl", "tr", "br", "bl"]) {
      const v = cornerValues(corners[c], box);
      if (!v) return null;
      r[c] = v.map((n) => Math.max(0, n));
    }
    const sides = [
      [r.tl[0] + r.tr[0], box.w],
      [r.bl[0] + r.br[0], box.w],
      [r.tl[1] + r.bl[1], box.h],
      [r.tr[1] + r.br[1], box.h],
    ];
    const f = Math.min(1, ...sides.filter(([sum]) => sum > 0).map(([sum, side]) => side / sum));
    return Object.fromEntries(Object.entries(r).map(([c, [x, y]]) => [c, [x * f, y * f]]));
  };
  /** Round-ended: every corner a half of the shorter side on both axes (a circle or a pill), and small. */
  const roundEnded = (drawn, box) => {
    const half = Math.min(box.w, box.h) / 2;
    return half * 2 <= roundMax + tolerance && Object.values(drawn).every((xy) => xy.every((r) => Math.abs(r - half) < tolerance));
  };
  /**
   * An inner box in an outer box's corner (`corner` tl|tr|bl|br); `ro` and `ri`
   * are drawn radii, `[horizontal, vertical]` (or one number for both). Closer
   * to both edges than the outer radius, the inner corner is nested: it must be
   * concentric, the same inset on both axes and, on each axis, the outer
   * radius less it. At least the outer radius away on either axis, the two
   * never share a curve.
   */
  const nesting = (outer, inner, ro, ri, corner) => {
    const [rox, roy] = Array.isArray(ro) ? ro : [ro, ro];
    const [rix, riy] = Array.isArray(ri) ? ri : [ri, ri];
    const dx = corner[1] === "l" ? inner.x - outer.x : outer.x + outer.w - (inner.x + inner.w);
    const dy = corner[0] === "t" ? inner.y - outer.y : outer.y + outer.h - (inner.y + inner.h);
    const nested = Math.min(rox, roy) > tolerance && dx > -tolerance && dy > -tolerance && dx < rox - tolerance && dy < roy - tolerance;
    const concentric = Math.abs(dx - dy) < tolerance && Math.abs(rox - rix - dx) < tolerance && Math.abs(roy - riy - dy) < tolerance;
    const fix = (n) => +n.toFixed(2);
    const want = Math.abs(rox - dx - (roy - dy)) < tolerance ? fix(rox - dx) : [fix(rox - dx), fix(roy - dy)];
    return { dx: fix(dx), dy: fix(dy), ro: [fix(rox), fix(roy)], ri: [fix(rix), fix(riy)], nested, concentric, want };
  };
  /**
   * In a page: the elevation of each shadow token, as `elevation()` writes it
   * (`card`, `popover`, then the desktop canvas's `panel`).
   * Tailwind inlines `--shadow-card` / `--shadow-popover` into their utilities
   * and emits no variable for them, so the app's values are read from the
   * per-theme `--elevation-*` they point at.
   */
  const tokensInPage = () =>
    ["card", "popover", "panel"].map((name) => {
      const probe = document.body.appendChild(document.createElement("span"));
      probe.style.boxShadow = `var(--shadow-${name}, var(--elevation-${name}))`;
      const value = elevation(getComputedStyle(probe).boxShadow);
      probe.remove();
      return value;
    });
  return { alpha, parseShadow, elevation, shadowProblem, cornerValues, radiusProblem, drawnCorners, roundEnded, nesting, tokensInPage };
}

/**
 * V1 and V2 on the visible elements of `roots`: every corner on the ladder
 * (or, for a small round-ended `[data-shape]` itself, round), concentric where
 * one box sits in another's corner, and no drop shadow but a token's. Runs in
 * the page; `rules` is `shapeRules()`.
 */
function shapeProblemsInPage(opts, rules) {
  const { rootSelector, fallbackBody, extraSelectors, skipFormControls, only } = opts;
  const root = document.querySelector(rootSelector) ?? (fallbackBody ? document.body : null);
  const roots = [...(root ? [root] : []), ...extraSelectors.flatMap((sel) => [...document.querySelectorAll(sel)])];
  const tokens = rules.tokensInPage();
  const box = (e) => {
    const r = e.getBoundingClientRect();
    return { x: r.x, y: r.y, w: r.width, h: r.height };
  };
  const nativeControl = (e) => skipFormControls && e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox");
  // A terminal's own DOM is its renderer's (xterm.js): its corners are not ours to hold to the ladder. V2 still applies.
  const thirdParty = (e) => e.closest(".xterm");
  const CORNERS = { tl: ["Top", "Left"], tr: ["Top", "Right"], bl: ["Bottom", "Left"], br: ["Bottom", "Right"] };
  const radiusOf = (st, c) => st[`border${CORNERS[c][0]}${CORNERS[c][1]}Radius`];
  const cornersOf = (st) => Object.fromEntries(Object.keys(CORNERS).map((c) => [c, radiusOf(st, c)]));
  const width = (st, side) => Number.parseFloat(st[`border${side}Width`]) || 0;
  const edge = (st, side) => Number.parseFloat(st[`border${side}Width`]) > 0 && st[`border${side}Style`] !== "none" && rules.alpha(st[`border${side}Color`]) > 0;
  const shadowed = (st) => rules.parseShadow(st.boxShadow).some((l) => l.visible);
  const fill = (st) => rules.alpha(st.backgroundColor) > 0 || st.backgroundImage !== "none";
  /** Draws anything at all: a fill, a line or a shadow. */
  const paints = (st) => fill(st) || ["Top", "Right", "Bottom", "Left"].some((side) => edge(st, side)) || shadowed(st);
  /** Draws something in corner `c` that the outer box's background does not already hide. */
  const paintsCorner = (st, c, outer) =>
    (fill(st) && st.backgroundColor !== outer.backgroundColor) || CORNERS[c].some((side) => edge(st, side)) || shadowed(st);
  const clips = (st) => [st.overflowX, st.overflowY].some((o) => o !== "visible");
  const elements = roots
    .flatMap((r) => [r, ...r.querySelectorAll("*")])
    .filter((e) => {
      const r = e.getBoundingClientRect();
      return r.width > 0 && r.height > 0 && getComputedStyle(e).visibility === "visible" && !nativeControl(e);
    });
  const problems = [];
  for (const e of elements) {
    const st = getComputedStyle(e);
    const b = box(e);
    const checked = !only || e.matches(only);
    const report = (rule, extra = {}) =>
      problems.push({
        rule,
        tag: e.tagName,
        id: e.getAttribute("data-testid") ?? e.getAttribute("data-event"),
        text: (e.textContent ?? "").trim().slice(0, 32),
        radius: st.borderRadius,
        shadow: st.boxShadow,
        ...extra,
      });
    if (!checked) continue;
    const shadow = rules.shadowProblem(st.boxShadow, tokens);
    if (shadow) report(shadow);
    if (thirdParty(e)) continue;
    const drawn = rules.drawnCorners(cornersOf(st), b);
    const round = e.hasAttribute("data-shape") && drawn && rules.roundEnded(drawn, b);
    const radius = round ? null : Object.keys(CORNERS).map((c) => rules.radiusProblem(radiusOf(st, c), b)).find(Boolean);
    if (radius) report(radius);
    if (!drawn) continue;
    // The nearest ancestor that draws itself is the box this one sits in.
    let outer = e.parentElement;
    while (outer && (outer.getBoundingClientRect().width === 0 || !paints(getComputedStyle(outer)))) outer = outer.parentElement;
    if (!outer || thirdParty(outer)) continue;
    const ost = getComputedStyle(outer);
    const ob = box(outer);
    const odrawn = rules.drawnCorners(cornersOf(ost), ob);
    if (!odrawn) continue;
    for (const c of Object.keys(CORNERS)) {
      if (!paintsCorner(st, c, ost)) continue;
      const n = rules.nesting(ob, b, odrawn[c], drawn[c], c);
      if (!n.nested || n.concentric) continue;
      // A square box flush in a corner that clips it (no gap to the outer's
      // line on either axis) is cut by that corner's own curve: concentric.
      const [y, x] = CORNERS[c];
      const flush = Math.abs(n.dx - width(ost, x)) < 0.6 && Math.abs(n.dy - width(ost, y)) < 0.6;
      if (drawn[c].every((r) => r < 0.5) && clips(ost) && flush) continue;
      report("not-concentric", { corner: c, outer: { tag: outer.tagName, radius: ost.borderRadius }, inset: [n.dx, n.dy], want: n.want });
      break;
    }
  }
  return problems;
}

/**
 * V1's ladder on each element matching `selector`, in a page: its four
 * corners read from their longhands at its drawn size, so a percentage counts
 * and corners that differ are each judged (the `border-radius` shorthand,
 * up to eight values, is never parsed). A small round-ended `[data-shape]`
 * may be round. One `missing` entry when nothing matches.
 */
function cornerProblemsInPage(selector, rules) {
  const found = [...document.querySelectorAll(selector)];
  if (!found.length) return [{ selector, problem: "missing" }];
  return found.flatMap((e) => {
    const st = getComputedStyle(e);
    const r = e.getBoundingClientRect();
    const box = { w: +r.width.toFixed(2), h: +r.height.toFixed(2) };
    const corners = { tl: st.borderTopLeftRadius, tr: st.borderTopRightRadius, br: st.borderBottomRightRadius, bl: st.borderBottomLeftRadius };
    const drawn = rules.drawnCorners(corners, box);
    if (e.hasAttribute("data-shape") && drawn && rules.roundEnded(drawn, box)) return [];
    const problem = Object.values(corners)
      .map((v) => rules.radiusProblem(v, box))
      .find(Boolean);
    return problem ? [{ selector, problem, id: e.getAttribute("data-testid"), corners, box }] : [];
  });
}

/** The same rules in Node, for a single measured corner. */
export const RULES = shapeRules(RADIUS_LADDER, TOLERANCE, ROUND_MAX);

/** The rules' source, to run in a page. */
const RULES_IN_PAGE = `(${shapeRules})(${JSON.stringify(RADIUS_LADDER)}, ${TOLERANCE}, ${ROUND_MAX})`;

/** The page's shadow tokens, for `RULES.shadowProblem` on a value measured there. */
export function elevationTokens(page) {
  return page.evaluate(`${RULES_IN_PAGE}.tokensInPage()`);
}

/** `cornerProblemsInPage` in `page`: `[]` when every corner of every match is on the ladder. */
export function cornerProblems(page, selector) {
  return page.evaluate(`(${cornerProblemsInPage})(${JSON.stringify(selector)}, ${RULES_IN_PAGE})`);
}

/** Run `shapeProblemsInPage` in `page` with the rules' source alongside it. */
function shapeProblems(page, opts) {
  return page.evaluate(`(${shapeProblemsInPage})(${JSON.stringify(opts)}, ${RULES_IN_PAGE})`);
}

/**
 * Measure V1–V5 visual invariants (corners on the ladder and concentric,
 * shadows from the elevation tokens, 1px borders, signal-gated non-neutral
 * colour) on visible DOM nodes inside `rootSelector` plus any portalled
 * `extraSelectors`. `only` narrows V1/V2 to the elements matching a selector.
 */
export async function inspectVisualInvariants(
  page,
  {
    rootSelector = "[data-fixture-root]",
    fallbackBody = true,
    extraSelectors = [],
    skipFormControls = false,
    signalSelector = "[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]",
    checkLeftBorder = true,
    only = null,
  } = {},
) {
  const invalidRadiusShadow = await shapeProblems(page, { rootSelector, fallbackBody, extraSelectors, skipFormControls, only });
  const { invalidBorderW, invalidColor } = await page.evaluate(
    ({ rootSelector, fallbackBody, extraSelectors, skipFormControls, signalSelector, checkLeftBorder }) => {
      const root = document.querySelector(rootSelector) ?? (fallbackBody ? document.body : null);
      const roots = [...(root ? [root] : []), ...extraSelectors.flatMap((sel) => [...document.querySelectorAll(sel)])];
      const probe = document.body.appendChild(document.createElement("span"));
      // Every neutral token, the layered surfaces and strokes included: they
      // lean a little cool. Kept with their alpha: an opaque token may be worn
      // at any opacity (`bg-fg/10`), a see-through one only at its own, so an
      // opaque colour cannot pass for the hover or selection tint (V5).
      const tokens = new Map();
      for (const name of ["app", "bg", "panel", "tray", "raised", "card", "pop", "hover", "selected", "border", "border-tray", "border-card", "border-pop", "border-field", "border-strong", "fg", "muted", "faint", "dim", "mark"]) {
        probe.style.color = `var(--color-${name})`;
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(getComputedStyle(probe).color);
        if (!m) continue;
        const key = `${m[1]},${m[2]},${m[3]}`;
        tokens.set(key, [...(tokens.get(key) ?? []), m[4] === undefined ? 1 : Number(m[4])]);
      }
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const alphas = tokens.get(`${m[1]},${m[2]},${m[3]}`);
        const a = m[4] === undefined ? 1 : Number(m[4]);
        // A see-through token's colour (and no opaque one's) is that token only at its own alpha,
        // however gray: the dark theme's hover, selection and lines are all white.
        if (alphas && !alphas.includes(1)) return alphas.some((t) => Math.abs(t - a) < 0.005);
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || !!alphas;
      };
      const isFormControl = (e) => e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox");
      const all = roots
        .flatMap((r) => [r, ...r.querySelectorAll("*")])
        .filter((e) => {
          const r = e.getBoundingClientRect();
          return checkLeftBorder ? r.width > 0 && r.height > 0 : r.width > 0;
        });
      const invalidBorderW = all
        .filter((e) => !(skipFormControls && isFormControl(e)))
        .map((e) => {
          const st = getComputedStyle(e);
          const widths = [st.borderTopWidth, st.borderRightWidth, st.borderBottomWidth, st.borderLeftWidth].map((w) => parseFloat(w) || 0);
          return { tag: e.tagName, maxW: Math.max(...widths), leftW: widths[3], signal: Boolean(e.closest("[data-signal],[data-edge]")) };
        })
        .filter((x) => x.maxW > 2 || (x.maxW === 2 && !x.signal));
      const invalidColor = all
        .filter((e) => !e.closest(signalSelector))
        .filter((e) => {
          const st = getComputedStyle(e);
          return !gray(st.color) || !gray(st.backgroundColor) || !gray(st.borderTopColor) || (checkLeftBorder && !gray(st.borderLeftColor));
        })
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), color: st.color, bg: st.backgroundColor, borderL: st.borderLeftColor };
        });
      return { invalidBorderW, invalidColor };
    },
    { rootSelector, fallbackBody, extraSelectors, skipFormControls, signalSelector, checkLeftBorder },
  );
  return { invalidRadiusShadow, invalidBorderW, invalidColor };
}

/** Everything measured on one page load. */
export async function measure(page) {
  // V1/V2 on the controls themselves: buttons, fields, tabs and lists.
  const invalidBorders = await shapeProblems(page, {
    rootSelector: "body",
    fallbackBody: true,
    extraSelectors: [],
    skipFormControls: false,
    only: "button,input,[role=tab],[role=listbox],[role=option]",
  });
  const measured = await page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const style = (e) => {
      if (!e) return null;
      const s = getComputedStyle(e);
      return {
        font: s.fontFamily,
        size: s.fontSize,
        weight: s.fontWeight,
        line: s.lineHeight,
        color: s.color,
        bg: s.backgroundColor,
        border: s.borderColor,
        borderW: s.borderWidth,
        radius: s.borderRadius,
        padding: s.padding,
        outline: `${s.outlineWidth} ${s.outlineStyle} ${s.outlineColor}`,
        outlineColor: s.outlineColor,
        outlineOffset: s.outlineOffset,
        shadow: s.boxShadow,
        transition: s.transition,
        transform: s.transform,
        opacity: s.opacity,
      };
    };
    const rows = [...document.querySelectorAll("[data-audit-row]")].map((r) => ({
      id: r.dataset.auditRow,
      rect: rect(r),
      label: style(r.querySelector("[data-audit-label] > div")),
      hint: style(r.querySelector("[data-audit-label] > div:nth-child(2)")),
      control: rect(r.querySelector("[data-audit-control]")),
    }));
    const trigger = document.querySelector('[data-audit-row="model"] button');
    const effort = document.querySelector('[data-audit-row="effort"] button');
    const empty = document.querySelector('[data-audit-row="empty"] button');
    const input = document.querySelector('[data-audit-row="name"] input');
    const activeTab = document.querySelector('[data-audit-row="grouping"] [data-active]');
    return {
      rows,
      header: rect(document.querySelector("header")),
      sectionTitle: rect(document.querySelector("h2")),
      trigger: { rect: rect(trigger), style: style(trigger) },
      effort: { style: style(effort) },
      input: { rect: rect(input), style: style(input) },
      activeTab: { rect: rect(activeTab), style: style(activeTab), focus: activeTab?.matches(":focus-visible") ?? null },
      switchTrack: rect(document.querySelector("[data-audit-switch-track]")),
      switchButton: rect(document.querySelector("[data-audit-switch]")),
      checkboxBox: rect(document.querySelector("[data-audit-checkbox]")),
      checkboxBoxStyle: style(document.querySelector("[data-audit-checkbox]")),
      checkboxCheck: (() => {
        const svg = document.querySelector("[data-audit-checkbox] svg");
        return svg ? { opacity: getComputedStyle(svg).opacity, color: getComputedStyle(svg).color } : null;
      })(),
      pageBg: getComputedStyle(document.body).backgroundColor,
      triggerAttrs: trigger ? Object.fromEntries([...trigger.attributes].map((a) => [a.name, a.value])) : null,
      chevronClass: trigger?.querySelector("svg")?.getAttribute("class") ?? null,
    };
  });
  return { ...measured, invalidBorders };
}
