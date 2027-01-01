// Live URL, cloud bar, catch-up, connection log, welcome/onboarding, desktop-app, and updates UI audit checks.
import { AUDIT_LANGS as CLOUD_BAR_LANGS, cornerProblems, inspectVisualInvariants } from "../lib/invariants.mjs";

export function createShellAndCloudChecks(ctx) {
  const { base, out, results, failures, snap, liveUrl, browser } = ctx;

/**
 * The element the page scrolls, and its size. The app keeps `body` fixed and
 * scrolls a container inside it; a plain page scrolls the window instead.
 * `fullPage` cannot see that container — it leaves everything below the first
 * viewport blank — so the live screenshots walk it in viewport-sized steps.
 */
async function liveScroller(page) {
  const handle = await page.evaluateHandle(() => {
    const scrollers = [...document.querySelectorAll("*")].filter((e) => {
      const style = getComputedStyle(e);
      return /(auto|scroll)/.test(style.overflowY) && e.scrollHeight > e.clientHeight + 1;
    });
    // The outermost scroller is the page's; a nested one is a panel inside it.
    return scrollers.find((e) => !scrollers.some((other) => other !== e && other.contains(e))) ?? null;
  });
  const element = handle.asElement();
  const size = element
    ? await element.evaluate((e) => ({ height: e.scrollHeight, viewport: e.clientHeight }))
    : await page.evaluate(() => ({ height: document.body.scrollHeight, viewport: window.innerHeight }));
  // Sticky bars (the header, and the security page's contents bar) cover the
  // top of every scrolled viewport. Step by less than a viewport so what they
  // hide was already visible at the previous slice's bottom.
  const overlap = await page.evaluate(() => {
    const sticky = [...document.querySelectorAll("*")].filter((e) => {
      if (e === document.body || e === document.documentElement) return false;
      const style = getComputedStyle(e);
      const rect = e.getBoundingClientRect();
      const top = parseFloat(style.top);
      // The header sticks at 0, a second bar at 56: both are at their own top.
      const stuck = rect.top <= 1 || (Number.isFinite(top) && Math.abs(rect.top - top) <= 1);
      return (
        (style.position === "sticky" || style.position === "fixed") &&
        stuck &&
        rect.height > 0 &&
        // Not the fixed body or a full-height rail: a top bar is short and wide.
        rect.height < window.innerHeight &&
        rect.width >= window.innerWidth / 2
      );
    });
    // Stacked bars (the header and the security page's contents bar) add up;
    // overlapping ones count once. Summing heights would double a nested bar.
    const spans = sticky
      .map((e) => {
        const rect = e.getBoundingClientRect();
        return [Math.max(0, rect.top), Math.min(window.innerHeight, rect.bottom)];
      })
      .filter(([top, bottom]) => bottom > top)
      .sort((a, b) => a[0] - b[0]);
    let total = 0;
    let end = 0;
    for (const [top, bottom] of spans) {
      const from = Math.max(top, end);
      if (bottom > from) total += bottom - from;
      end = Math.max(end, bottom);
    }
    return total;
  });
  return { handle, element, ...size, overlap };
}

/** Scroll the page's own scroller (or the window) to `top` and let it paint. */
async function scrollLive(page, scroller, top) {
  if (scroller) await scroller.evaluate((e, top) => (e.scrollTop = top), top);
  else await page.evaluate((top) => window.scrollTo(0, top), top);
  await page.waitForTimeout(100);
}

async function auditLive(view) {
  const page = await browser.newPage({ viewport: { width: view.width, height: view.height }, deviceScaleFactor: 1 });
  await page.goto(liveUrl, { waitUntil: "networkidle" });
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(300);
  const { handle, element, height, viewport, overlap } = await liveScroller(page);
  // Measure and capture the same initial state, even when the URL has a hash.
  await scrollLive(page, element, 0);
  const snapshot = await page.evaluate(() => {
    const rect = (e) => {
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const style = (e) => {
      const s = getComputedStyle(e);
      return { size: s.fontSize, weight: s.fontWeight, color: s.color, bg: s.backgroundColor, border: s.borderColor, radius: s.borderRadius, padding: s.padding, shadow: s.boxShadow, outline: `${s.outlineWidth} ${s.outlineStyle} ${s.outlineColor}` };
    };
    return [...document.querySelectorAll("button,input,select,textarea,[role=tab],[role=combobox],h1,h2")].filter((e) => e.getBoundingClientRect().width > 0).map((e) => ({
      tag: e.tagName,
      role: e.getAttribute("role"),
      text: (e.innerText || e.getAttribute("placeholder") || "").trim().replace(/\s+/g, " ").slice(0, 80),
      rect: rect(e),
      style: style(e),
    }));
  });
  results.push({ mode: "live", url: liveUrl, viewport: view.name, controls: snapshot });
  // One image per viewport, from the top: a `fullPage` image of this app is
  // 1440×20602 and mostly blank, because the scroll container inside the fixed
  // body never paints below the fold, and it is too tall for a model to accept.
  try {
    await snap(page, { path: `${out}/live-${view.name}.png` });
    const step = Math.max(64, viewport - Math.ceil(overlap));
    if (height > viewport && viewport > 0) {
      let part = 2;
      for (let top = step; top < height; top += step) {
        await scrollLive(page, element, Math.min(top, height - viewport));
        await snap(page, { path: `${out}/live-${view.name}-${part}.png` });
        part += 1;
      }
    }
  } finally {
    await handle.dispose();
  }
  await page.close();
}

/**
 * The cloud bar (`features/cloud/cloud-bar.tsx`) in each state of its
 * connection, in every language the app ships: one 28px strip, with the
 * device switcher drawn (an account of two devices, as most are); every
 * state's words and the device's name whole, with no ellipsis, at a phone's
 * width as on a desktop (the fixture draws each state at its widest: two-digit
 * countdowns, the longest relay city); between tries, a countdown that is a
 * real button with a name and the 2px focus ring, never "0 s", and whole in
 * the strip before the buttons; while a channel is opened, the step in words;
 * live, the path indicator and no words — a slow hub path said as slow
 * ("slow · ≥10 s", whole), never as a round trip. Captured: the whole fixture in each
 * language, and in English each state's strip on its own and the focused
 * countdown. Each state's free space (the strip's spacer) is in
 * measurements.json.
 */
/** The English words the bar says for each fixture state. */
const CLOUD_BAR_WORDS = {
  hub: "reaching the hub…",
  "hub-retry": "no hub",
  "clock-skew-retry": "clock off",
  "too-many-tabs-retry": "tab limit",
  presence: "finding the device…",
  relay: "Tokyo relay…",
  "relay-long": "San Francisco relay…",
  handshake: "handshake…",
  connecting: "connecting…",
  "device-retry": "no reply",
  offline: "device offline",
  refused: "refuses this browser",
  "refused-relay": "refuses this browser",
  "refused-relay-throttled": "refuses this browser",
  unconfirmed: "confirmation pending",
  unsaved: "access not saved",
};
/** A slow hub path in each language, as the `live-slow` state draws it (a probe out 10 s), never a round trip in ms. */
const CLOUD_BAR_SLOW = {
  en: /^slow · ≥10 s$/,
  "zh-CN": /^慢 · ≥10 秒$/,
  "zh-TW": /^慢 · ≥10 秒$/,
  ja: /^低速 · ≥10 秒$/,
};
/** The countdown in each language: a whole number of seconds, at least 1. */
const CLOUD_BAR_COUNTDOWN = {
  en: /^retry [1-9]\d* s$/,
  "zh-CN": /^[1-9]\d* 秒后重试$/,
  "zh-TW": /^[1-9]\d* 秒後重試$/,
  ja: /^[1-9]\d* 秒で再試行$/,
};

/**
 * What the cloud-bar fixture's page draws, state by state (`[data-audit-row]`):
 * the strip and its parts — the device's name and the words, each with
 * whether it is cut short; the switcher; the countdown; the strip's free
 * space — and, for the catch-up states, the catch-up's words wherever they are
 * drawn (in the offline notice, in the strip, or on a line of their own under
 * it) with the box that would cut them.
 */
function cloudBarSnapshot(page) {
  return page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1) };
    };
    // Cut short by its box: an ellipsis (`truncate`) or a clip. The text's
    // own width (a range over it) and the box's scroll width both say so.
    const cut = (e) => {
      if (!e) return null;
      const range = document.createRange();
      range.selectNodeContents(e);
      const natural = range.getBoundingClientRect().width;
      const shown = e.getBoundingClientRect().width;
      return { natural: +natural.toFixed(1), shown: +shown.toFixed(1), truncated: e.scrollWidth > e.clientWidth || natural > shown + 0.5 };
    };
    const visible = (e) => e && e.getBoundingClientRect().width > 0;
    return {
      states: [...document.querySelectorAll("[data-audit-row]")].map((section) => {
        const bar = section.querySelector("[data-cloud-bar]");
        const label = bar?.querySelector("[data-connection]");
        const words = label?.querySelector(".truncate");
        const button = bar?.querySelector('[data-testid="retry-now"]');
        const next = bar?.querySelector('[data-testid="my-devices"]');
        // The catch-up's words: the notice has them in its line at desktop width and on a line of their own below it,
        // the strip after its words at desktop width and on a line under it below that — the one drawn.
        const catchUp = [...section.querySelectorAll('[data-testid="catch-up"]')].find(visible) ?? null;
        const clip = catchUp?.closest(".truncate") ?? null;
        const box = catchUp?.closest("[data-catch-up]") ?? null;
        const spacer = bar?.querySelector(":scope > .flex-1");
        // What the words' line has left after them: in the strip, its spacer; on a line of their own, up to its padding; in
        // the notice's line, up to its end (the read-only sentence after them gives way first).
        const after = () => {
          const end = catchUp.getBoundingClientRect().right;
          if (box?.dataset.catchUp === "bar") return spacer?.getBoundingClientRect().width ?? 0;
          if (box?.dataset.catchUp === "line") return box.getBoundingClientRect().right - parseFloat(getComputedStyle(box).paddingRight) - end;
          return (clip?.getBoundingClientRect().right ?? end) - end;
        };
        return {
          name: section.dataset.auditRow,
          bar: rect(bar),
          device: cut(bar?.querySelector('[data-testid="bar-machine-name"]')),
          switcher: rect(bar?.querySelector('[data-testid="machine-switcher"]')),
          label: label ? { kind: label.dataset.connection, rect: rect(label), text: (words?.textContent ?? "").trim(), words: cut(words) } : null,
          // What the strip has left over: nothing had to give way while it is above 0.
          free: +(bar?.querySelector(":scope > .flex-1")?.getBoundingClientRect().width ?? 0).toFixed(1),
          path: bar?.querySelector("[data-path]")?.getAttribute("data-path") ?? null,
          latency: (() => {
            const e = bar?.querySelector("[data-path] [data-latency]");
            return e ? { text: (e.textContent ?? "").trim(), slow: e.hasAttribute("data-slow"), ...cut(e) } : null;
          })(),
          button: button
            ? { tag: button.tagName, type: button.getAttribute("type"), name: button.getAttribute("aria-label"), text: (button.textContent ?? "").trim(), rect: rect(button) }
            : null,
          next: rect(next),
          catchUp: catchUp
            ? {
                where: box?.getAttribute("data-catch-up") ?? null,
                text: (catchUp.textContent ?? "").trim(),
                title: catchUp.getAttribute("title"),
                rect: rect(catchUp),
                clip: rect(clip),
                // A line of its own, or the strip's span: nothing else in its box, so the box must not be cut either.
                cut: clip && clip.textContent.trim() === (catchUp.textContent ?? "").trim() ? cut(clip) : null,
                free: +after().toFixed(1),
              }
            : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
}

/**
 * The checks every state of the strip passes, whatever else it shows: 28px;
 * the switcher drawn; the device's name and the state's words whole; live,
 * the path indicator and no words; a countdown only between tries (`-retry`
 * states), a real button, its words in the language, whole in the strip
 * before the buttons.
 */
function checkCloudBarState(state, where, view, fail) {
  if (Math.round(state.bar?.h ?? 0) !== 28) fail("cloud-bar.height", { ...where, h: state.bar?.h }, "a 28px strip");
  if (!state.switcher || state.switcher.w < 1) fail("cloud-bar.switcher", { ...where, switcher: state.switcher }, "the device switcher drawn, as for an account of two devices");
  if (state.device?.truncated) fail("cloud-bar.name-truncated", { ...where, ...state.device }, "the device's name whole, no ellipsis");
  if (state.name === "live" || state.name.startsWith("live-")) {
    if (state.label) fail("cloud-bar.live-words", { ...where, label: state.label }, "no words while live");
    if (state.path !== "relay") fail("cloud-bar.live-path", { ...where, path: state.path }, "the path indicator");
    if (state.latency?.truncated) fail("cloud-bar.latency-truncated", { ...where, ...state.latency }, "the indicator's round trip (or slowness) whole");
    const slow = state.name === "live-slow";
    if (slow !== Boolean(state.latency?.slow)) fail("cloud-bar.live-slow", { ...where, latency: state.latency }, slow ? "a slow path said as slow" : "a round trip, not slowness");
    if (slow && !CLOUD_BAR_SLOW[where.lang].test(state.latency?.text ?? "")) fail("cloud-bar.slow-words", { ...where, text: state.latency?.text }, `${CLOUD_BAR_SLOW[where.lang]}`);
    return;
  }
  if (!state.label) {
    fail("cloud-bar.label", where, "words for the state");
    return;
  }
  if (state.label.words?.truncated) fail("cloud-bar.words-truncated", { ...where, text: state.label.text, ...state.label.words }, "the state's words whole, no ellipsis");
  if (where.lang === "en" && CLOUD_BAR_WORDS[state.name] && state.label.text !== CLOUD_BAR_WORDS[state.name]) {
    fail("cloud-bar.words", { ...where, text: state.label.text }, CLOUD_BAR_WORDS[state.name]);
  }
  const waits = /(^|-)retry$/.test(state.name);
  if (!waits) {
    if (state.button) fail("cloud-bar.no-retry", where, "no countdown while a try is under way");
    return;
  }
  const b = state.button;
  if (!b || b.tag !== "BUTTON" || b.type !== "button" || !b.name) fail("cloud-bar.retry-button", { ...where, button: b }, "a <button type=button> with an aria-label");
  if (!b) return;
  if (!CLOUD_BAR_COUNTDOWN[where.lang].test(b.text)) fail("cloud-bar.countdown", { ...where, text: b.text }, `${CLOUD_BAR_COUNTDOWN[where.lang]}`);
  const inside = b.rect.x >= (state.bar?.x ?? 0) - 0.5 && b.rect.right <= Math.min(state.next?.x ?? Infinity, view.width) + 0.5;
  if (!inside || b.rect.w < 1) fail("cloud-bar.countdown-visible", { ...where, button: b.rect, next: state.next }, "the whole countdown in the strip, before the buttons");
}

/** Load the cloud-bar fixture (`states`: another set of its states) in `lang`, as tall as it is, and measure it. */
async function loadCloudBar(page, view, theme, lang, states = null) {
  await page.goto(`${base}ui-audit/index.html?fixture=cloud-bar${states ? `&states=${states}` : ""}&lang=${lang}&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  if (states) await page.waitForSelector("[data-fixture-root]");
  // Every state in one image: the page as tall as the fixture, since the
  // body is fixed and nothing below the fold paints. Only the width lays
  // the strip out.
  const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  if (tall > view.height) await page.setViewportSize({ width: view.width, height: tall });
  await page.waitForTimeout(250);
  const snapshot = await cloudBarSnapshot(page);
  // V1/V2 on the strip's buttons: corners on the ladder and concentric, no drop shadow but a token's.
  const { invalidRadiusShadow } = await inspectVisualInvariants(page, { only: "[data-cloud-bar] button" });
  return { ...snapshot, invalid: invalidRadiusShadow };
}

async function auditCloudBar(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cloud-bar", id, actual, expected });

  for (const lang of CLOUD_BAR_LANGS) {
    const before = await loadCloudBar(page, view, theme, lang);
    await snap(page, { path: `${out}/cloud-bar${lang === "en" ? "" : `-${lang}`}-${theme}-${view.name}.png` });
    let focus = null;
    if (lang === "en") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-cloud-bar]`), { path: `${out}/cloud-bar-${state.name}-${theme}-${view.name}.png` });
      }
      // Keyboard focus on the countdown, as a keyboard user gets it.
      const retry = page.locator('[data-audit-row="device-retry"] [data-testid="retry-now"]');
      await retry.focus();
      focus = await retry.evaluate((e) => {
        const s = getComputedStyle(e);
        return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset };
      });
      await snap(page.locator('[data-audit-row="device-retry"] [data-cloud-bar]'), { path: `${out}/cloud-bar-focus-${theme}-${view.name}.png` });
      if (!focus.focusVisible || focus.style === "none" || parseFloat(focus.width) < 2) fail("cloud-bar.focus", focus, "2px visible outline on the countdown");

      // Cloud bar connection path popover (`path-card`): 2C menu rows (32px desktop / 44px touch, 11px padding,
      // rounded-sm concentric inside p-px rounded-md popover), separator, and vertically aligned trigger icons.
      const pathTrigger = page.locator('[data-audit-row="live"] [data-path="relay"]');
      await pathTrigger.click();
      await page.waitForSelector('[data-testid="path-card"]', { timeout: 3_000 });
      await page.waitForTimeout(120);
      const firstAction = page.locator('[data-testid="path-card"] button').first();
      await firstAction.hover();
      await page.waitForTimeout(80);
      const pathCard = await page.evaluate(() => {
        const trigger = document.querySelector('[data-audit-row="live"] [data-path="relay"]');
        const direct = trigger?.querySelector('[data-icon="direct"]');
        const relay = trigger?.querySelector('[data-icon="relay"]');
        const latency = trigger?.querySelector("[data-latency]");
        const midY = (el) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return +(r.top + r.height / 2).toFixed(2);
        };
        const card = document.querySelector('[data-testid="path-card"]');
        const popup = card?.parentElement ?? null;
        const buttons = card ? [...card.querySelectorAll("button")] : [];
        return {
          triggerMidY: { direct: midY(direct), relay: midY(relay), latency: midY(latency) },
          hasSeparator: Boolean(card?.querySelector('[role="separator"]')),
          popup: popup ? { padding: getComputedStyle(popup).padding, radius: getComputedStyle(popup).borderRadius } : null,
          buttons: buttons.map((b) => {
            const s = getComputedStyle(b);
            return {
              text: (b.textContent ?? "").trim(),
              height: +b.getBoundingClientRect().height.toFixed(1),
              paddingLeft: s.paddingLeft,
              paddingRight: s.paddingRight,
              radius: s.borderRadius,
              overflow: b.scrollWidth > b.clientWidth,
            };
          }),
        };
      });
      const pathCardVisuals = await inspectVisualInvariants(page, { only: '[data-testid="path-card"], [data-testid="path-card"] button' });
      const wantRowH = view.name === "mobile" ? 44 : 32;
      const midYs = [pathCard.triggerMidY.direct, pathCard.triggerMidY.relay, pathCard.triggerMidY.latency];
      const triggerAligned = midYs.every((v) => v !== null) && Math.max(...midYs) - Math.min(...midYs) <= 1.5;
      if (!triggerAligned) fail("cloud-bar.path-trigger-align", pathCard.triggerMidY, "DirectIcon, RelayIcon, and latency text vertically aligned within 1.5px");
      if (!pathCard.hasSeparator || pathCard.buttons.length !== 2) {
        fail("cloud-bar.path-card-structure", pathCard, "path-card renders separator and 2 menu action buttons");
      }
      if (!pathCard.popup || pathCard.popup.padding !== "1px" || pathCard.popup.radius !== "6px") {
        fail("cloud-bar.path-card-popup", pathCard.popup, "path-card popover uses 1px padding and 6px radius");
      }
      for (const btn of pathCard.buttons) {
        if (btn.height < wantRowH - 0.5 || btn.paddingLeft !== "11px" || btn.paddingRight !== "11px" || btn.radius !== "4px" || btn.overflow) {
          fail("cloud-bar.path-card-row", { btn, wantRowH }, `menu row >= ${wantRowH}px tall, 11px horizontal padding, 4px radius, zero overflow`);
        }
      }
      if (pathCardVisuals.invalidRadiusShadow.length) {
        fail("cloud-bar.path-card-concentric", pathCardVisuals.invalidRadiusShadow.slice(0, 5), "V1/V2 concentric path-card menu rows");
      }
      await page.keyboard.press("Escape");
      await page.waitForTimeout(80);
    }
    results.push({ mode: "cloud-bar", lang, theme, viewport: view.name, before, focus });

    for (const state of before.states) checkCloudBarState(state, { lang, state: state.name }, view, fail);
    if (before.overflow.doc > before.overflow.win + 1) fail("cloud-bar.overflow", { lang, ...before.overflow }, "no horizontal overflow");
    if (before.invalid.length) fail("cloud-bar.radius-shadow", { lang, invalid: before.invalid }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
  }
  await page.close();
}

/** The catch-up's words for each kind of catch-up state, in every language the app ships. */
const CATCH_UP_WORDS = {
  en: { index: "updating from hub · session list", sessions: "updating from hub · sessions 3/7", pages: "updating from hub · sessions 3/7 · 42%" },
  "zh-CN": { index: "正在从云端更新 · 会话列表", sessions: "正在从云端更新 · 会话 3/7", pages: "正在从云端更新 · 会话 3/7 · 42%" },
  "zh-TW": { index: "正在從雲端更新 · 工作階段清單", sessions: "正在從雲端更新 · 工作階段 3/7", pages: "正在從雲端更新 · 工作階段 3/7 · 42%" },
  ja: { index: "ハブから更新中 · セッション一覧", sessions: "ハブから更新中 · セッション 3/7", pages: "ハブから更新中 · セッション 3/7 · 42%" },
};

/**
 * The cloud bar while the offline copy catches up from the hub
 * (`?fixture=cloud-bar&states=catch-up`), drawn as the connection's states
 * are (the switcher, two devices) and held to the same checks, in every
 * language the app ships — and its words whole, with no ellipsis, at a
 * phone's width as on a desktop: in the offline notice after the copy's time
 * at desktop width and on a line of their own at a phone's; with no notice,
 * after the strip's words at desktop width and on a line of their own under
 * the strip at a phone's (where the strip's words leave them no room); the
 * retry countdown beside them whole. Captured: the whole fixture in each
 * language, and in English and Chinese each state's strip with what is under
 * it. Each state's words' free space in their line is in measurements.json.
 */
async function auditCatchUp(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cloud-bar-catch-up", id, actual, expected });
  for (const lang of CLOUD_BAR_LANGS) {
    const before = await loadCloudBar(page, view, theme, lang, "catch-up");
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/cloud-bar-catch-up${tag}-${theme}-${view.name}.png` });
    if (lang === "en" || lang === "zh-CN") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-catch-up-shot]`), { path: `${out}/cloud-bar-${state.name}${tag}-${theme}-${view.name}.png` });
      }
    }
    results.push({ mode: "cloud-bar-catch-up", lang, theme, viewport: view.name, before });
    for (const state of before.states) {
      const where = { lang, state: state.name };
      checkCloudBarState(state, where, view, fail);
      const kind = state.name.endsWith("index") ? "index" : state.name.endsWith("sessions") ? "sessions" : "pages";
      const noticed = !state.name.includes("-bar-") && state.name !== "catch-up-retry";
      const expectedWhere = noticed ? "notice" : view.name === "mobile" ? "line" : "bar";
      const c = state.catchUp;
      if (!c || c.where !== expectedWhere) {
        fail("catch-up.where", { ...where, where: c?.where ?? null }, expectedWhere);
        continue;
      }
      if (c.text !== CATCH_UP_WORDS[lang][kind]) fail("catch-up.words", { ...where, text: c.text }, CATCH_UP_WORDS[lang][kind]);
      const whole = c.clip && c.rect.x >= c.clip.x - 0.5 && c.rect.right <= c.clip.right + 0.5 && !c.cut?.truncated;
      if (!whole) fail("catch-up.truncated", { ...where, text: c.text, words: c.rect, clip: c.clip, cut: c.cut }, "the catch-up's words whole, no ellipsis");
      if (kind !== "index" && !c.title) fail("catch-up.title", where, "a tooltip saying what the counts are");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("catch-up.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The connection log's views, word for word, in every language the app ships. */
const CONNECTION_LOG_FILTERS = {
  en: ["all", "events", "problems"],
  "zh-CN": ["全部", "事件", "问题"],
  "zh-TW": ["全部", "事件", "問題"],
  ja: ["すべて", "イベント", "問題"],
};

/**
 * The connection log (`?fixture=connection-log`, `features/cloud/connection-log.tsx`)
 * open over 「这台设备」's rows: a shared dialog (§3) widened for a log, inside
 * the viewport with its 16px margin at either width; the segmented views at
 * 32px with their words whole, word for word; the dialog's actions at 28px
 * (§2), their words whole and inside the dialog (the toolbar wraps on a
 * phone); every line mono at 11px, wrapping inside the list (no sideways
 * scroll); corners on the ladder and concentric, no drop shadow but a
 * token's (V1, V2); colour only on a
 * level that is a signal (V4); and, closed (`&view=setting`), the row under
 * 「这台设备」 with its 28px action (36px on touch). Captured:
 * `connection-log[-<lang>]-<theme>-<viewport>.png` and
 * `connection-log-setting-<theme>-<viewport>.png`.
 */
/**
 * The log and a webfont that lands late (`connection-log.tsx`): the first
 * paint is in the fallback face; when the font arrives the lines wrap anew and
 * the list still ends at its newest line. A reader who scrolled up is left
 * where they are when the fonts change again; one who then comes back down in
 * a single step, to the very spot the list last moved itself to, has it
 * follow the newest again when the lines grow. Once the log closes it no
 * longer listens for the fonts.
 */
async function auditConnectionLogFont(context, fail) {
  const LIST = "[data-testid='connection-log-list']";
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(() => {
    const live = (window.__fontListeners = { count: 0 });
    const add = FontFaceSet.prototype.addEventListener;
    const remove = FontFaceSet.prototype.removeEventListener;
    FontFaceSet.prototype.addEventListener = function (type, ...rest) {
      if (type === "loadingdone") live.count++;
      return add.call(this, type, ...rest);
    };
    FontFaceSet.prototype.removeEventListener = function (type, ...rest) {
      if (type === "loadingdone") live.count--;
      return remove.call(this, type, ...rest);
    };
  });
  // Hold every font file back, so the lines are drawn and scrolled before it arrives.
  await page.route(/\.woff2(\?.*)?$/, async (route) => {
    await new Promise((done) => setTimeout(done, 1200));
    await route.continue();
  });
  const state = () =>
    page.evaluate((sel) => {
      const list = document.querySelector(sel);
      if (!list) return null;
      return { top: list.scrollTop, height: list.scrollHeight, gap: +(list.scrollHeight - list.clientHeight - list.scrollTop).toFixed(1), fonts: document.fonts.status, listeners: window.__fontListeners.count };
    }, LIST);
  // Two frames: a scroll is handled before the next frame's callbacks.
  const frames = () => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  await page.goto(`${base}ui-audit/index.html?fixture=connection-log&lang=en&theme=light`);
  await page.waitForSelector(`${LIST} li[data-event]`);
  const early = await state();
  await page.evaluate(() => document.fonts.ready);
  await frames();
  const landed = await state();
  // A reader scrolls up, then the fonts change once more.
  await page.locator(LIST).hover();
  await page.mouse.wheel(0, -600);
  await page.waitForTimeout(200);
  const up = await state();
  await page.evaluate(() => document.fonts.dispatchEvent(new Event("loadingdone")));
  await page.waitForTimeout(100);
  const stayed = await state();
  // Back down in one step, no frame on the way through the last 24px, then the lines grow.
  await page.evaluate((sel) => {
    const list = document.querySelector(sel);
    list.scrollTop = list.scrollHeight;
  }, LIST);
  await frames();
  const back = await state();
  await page.addStyleTag({ content: `${LIST} li { padding-bottom: 4px; }` });
  await page.evaluate(() => document.fonts.dispatchEvent(new Event("loadingdone")));
  await frames();
  const followed = await state();
  // Closed, the log is gone and so is its listener.
  await page.keyboard.press("Escape");
  await page.waitForSelector(LIST, { state: "detached", timeout: 3_000 }).catch(() => undefined);
  const closed = await page.evaluate((sel) => ({ list: !!document.querySelector(sel), listeners: window.__fontListeners.count }), LIST);
  await page.evaluate(() => document.fonts.dispatchEvent(new Event("loadingdone")));
  await page.close();
  const record = { early, landed, up, stayed, back, followed, closed, errors };
  results.push({ mode: "connection-log-font", ...record });
  if (!early || early.fonts !== "loading") fail("connection-log.font-late", record, "the first paint before the webfont lands");
  if (!landed || landed.gap > 1) fail("connection-log.font-newest", record, "the newest line in view (within 1px of the end) after the webfont lands");
  if (!up || up.gap < 24) fail("connection-log.font-scroll-up", record, "the reader's scroll away from the end");
  else if (!stayed || Math.abs(stayed.top - up.top) > 1) fail("connection-log.font-reader-kept", record, "a reader who scrolled up left where they are when the fonts change");
  if (!back || !landed || back.gap > 1 || Math.abs(back.top - landed.top) > 1) fail("connection-log.font-back", record, "the reader back at the end, where the list last put itself");
  else if (!followed || followed.height <= back.height || followed.gap > 1) fail("connection-log.font-follows-again", record, "the list taller and still at its newest line (within 1px of the end) once the reader is back");
  if (closed.list || closed.listeners !== 0) fail("connection-log.font-unmount", record, "the closed log gone, listening for the fonts no more");
  if (errors.length) fail("connection-log.font-errors", record, "no page error");
}

async function auditConnectionLog(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "connection-log", id, actual, expected });
  for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=connection-log&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-testid='connection-log-list'] li[data-event]");
    // The list scrolls itself to the newest line after it is drawn.
    await page.waitForTimeout(50);
    const visuals = await inspectVisualInvariants(page, {
      rootSelector: "[role='dialog']",
      fallbackBody: false,
      signalSelector: "[data-signal]",
      checkLeftBorder: false,
    });
    const seen = await page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1), bottom: +r.bottom.toFixed(1) };
      };
      const whole = (e) => !!e && e.scrollWidth <= e.clientWidth + 1;
      // At its newest line: scrolled to within 1px of the end, or its last line's foot inside the list.
      const atEnd = (list) => {
        const last = list.querySelector("li[data-event]:last-of-type") ?? [...list.querySelectorAll("li[data-event]")].at(-1);
        const box = list.getBoundingClientRect();
        const foot = last?.getBoundingClientRect().bottom ?? Infinity;
        return { gap: +(list.scrollHeight - list.clientHeight - list.scrollTop).toFixed(1), lastInView: foot > box.top && foot <= box.bottom + 1 };
      };
      const dialog = document.querySelector("[role='dialog']");
      const list = document.querySelector("[data-testid='connection-log-list']");
      const rows = [...document.querySelectorAll("[data-testid='connection-log-list'] li[data-event]")];
      return {
        dialog: rect(dialog),
        win: { w: window.innerWidth, h: window.innerHeight },
        tabs: rect(document.querySelector("[data-testid='connection-log'] [role='tablist']")),
        tabWords: [...document.querySelectorAll("[data-testid^='connection-log-filter-']")].map((e) => ({ text: (e.textContent ?? "").trim(), whole: whole(e) })),
        buttons: ["copy", "download", "clear"].map((name) => {
          const e = document.querySelector(`[data-testid='connection-log-${name}']`);
          return { name, rect: rect(e), whole: whole(e), text: (e?.textContent ?? "").trim() };
        }),
        list: list ? { rect: rect(list), sideways: list.scrollWidth > list.clientWidth + 1, ...atEnd(list) } : null,
        rows: rows.length,
        rowStyle: rows.slice(0, 3).map((e) => ({ size: getComputedStyle(e).fontSize, mono: /mono|Menlo|Monaco|Consolas/i.test(getComputedStyle(e).fontFamily) })),
        pages: document.querySelectorAll("[data-testid='connection-log-page']").length,
        signals: [...document.querySelectorAll("[data-testid='connection-log-list'] [data-signal]")].map((e) => e.getAttribute("data-signal")),
      };
    });
    seen.invalid = visuals.invalidRadiusShadow;
    seen.colour = visuals.invalidColor;
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/connection-log${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "connection-log", lang, theme, viewport: view.name, ...seen });
    const where = { lang };
    const d = seen.dialog;
    if (!d) {
      fail("connection-log.dialog", where, "the dialog open");
      continue;
    }
    if (d.x < 15 || d.right > seen.win.w - 15 || d.y < 15 || d.bottom > seen.win.h - 15) fail("connection-log.inside", { ...where, dialog: d, win: seen.win }, "the dialog inside the viewport, 16px from its edges");
    if (view.name === "desktop" && d.w < 800) fail("connection-log.wide", { ...where, w: d.w }, "a dialog wide enough for a log (56rem at desktop width)");
    if (Math.round(seen.tabs?.h ?? 0) !== 32) fail("connection-log.tabs", { ...where, tabs: seen.tabs }, "the segmented views at 32px");
    const words = seen.tabWords.map((w) => w.text);
    if (JSON.stringify(words) !== JSON.stringify(CONNECTION_LOG_FILTERS[lang])) fail("connection-log.tab-words", { ...where, words }, CONNECTION_LOG_FILTERS[lang].join(" · "));
    if (seen.tabWords.some((w) => !w.whole)) fail("connection-log.tab-whole", { ...where, words: seen.tabWords }, "every view's word whole");
    for (const b of seen.buttons) {
      if (Math.round(b.rect?.h ?? 0) !== 28) fail("connection-log.button", { ...where, button: b }, "a 28px dialog action");
      if (!b.whole || !b.rect || b.rect.x < d.x || b.rect.right > d.right) fail("connection-log.button-whole", { ...where, button: b, dialog: d }, "the action's words whole, inside the dialog");
    }
    if (!seen.list || seen.list.sideways) fail("connection-log.wrap", { ...where, list: seen.list }, "lines wrap inside the list, no sideways scroll");
    if (seen.list && !(seen.list.gap <= 1 || seen.list.lastInView)) fail("connection-log.newest", { ...where, list: seen.list }, "the list at its newest line: within 1px of its end, or the last line's foot in view");
    if (seen.rows < 10) fail("connection-log.rows", { ...where, rows: seen.rows }, "the fixture's lines drawn");
    if (seen.rowStyle.some((s) => s.size !== "11px" || !s.mono)) fail("connection-log.type", { ...where, rows: seen.rowStyle }, "every line mono at 11px");
    if (seen.pages !== 2) fail("connection-log.pages", { ...where, pages: seen.pages }, "the page before a reload and this page, each under a line of its own");
    if (seen.invalid.length) fail("connection-log.radius-shadow", { ...where, invalid: seen.invalid.slice(0, 5) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
    if (seen.colour.length) fail("connection-log.colour", { ...where, colour: seen.colour.slice(0, 5) }, "colour only on a level that is a signal");
    if (!seen.signals.includes("failed") || !seen.signals.includes("warn")) fail("connection-log.signals", { ...where, signals: seen.signals }, "errors and warnings marked as signals");
  }
  await auditConnectionLogFont(context, fail);
  // Closed: the row under 「这台设备」 that opens it.
  await page.goto(`${base}ui-audit/index.html?fixture=connection-log&view=setting&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-testid='connection-log-setting']");
  const row = await page.evaluate(() => {
    const r = (e) => {
      const b = e?.getBoundingClientRect();
      return b ? { x: +b.x.toFixed(1), w: +b.width.toFixed(1), h: +b.height.toFixed(1), right: +b.right.toFixed(1) } : null;
    };
    const button = document.querySelector("[data-testid='connection-log-setting-open']");
    return { row: r(document.querySelector("[data-testid='connection-log-setting']")), direct: r(document.querySelector("[data-testid='direct-connections']")), button: r(button), radius: button ? getComputedStyle(button).borderRadius : null };
  });
  await snap(page, { path: `${out}/connection-log-setting-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "connection-log-setting", theme, viewport: view.name, ...row });
  const want = view.name === "mobile" ? 36 : 28;
  if (Math.round(row.button?.h ?? 0) !== want) fail("connection-log.setting-button", row, `a ${want}px action (§2: 28px, 36px on touch)`);
  if (!row.row || !row.direct || row.row.x !== row.direct.x || row.row.w !== row.direct.w) fail("connection-log.setting-row", row, "the same edges as the direct-connection row above it");
  const corners = await cornerProblems(page, "[data-testid='connection-log-setting-open']");
  if (corners.length) fail("connection-log.setting-radius", { ...row, corners }, "an action's corners on the ladder (V1)");
  await page.close();
}

/** The desktop app's guide screens and its server's setup page (`?fixture=welcome&screen=`). */
const WELCOME_SCREENS = ["welcome", "tools", "where", "first", "wrap", "setup"];
/**
 * Each system the app is built for, with what its window's bridge says of
 * Start at Login (both apps have it) and of a tray host (yes, except stock
 * GNOME without the AppIndicator extension), and an app that says it has
 * neither, on the screens that change for that.
 */
const WELCOME_SYSTEMS = [
  { name: "darwin", platform: "darwin", bridge: "1", tray: "1", screens: WELCOME_SCREENS, edition: { en: "Droppen for Mac", "zh-CN": "Droppen · Mac 版" } },
  { name: "linux", platform: "linux", bridge: "1", tray: "1", screens: WELCOME_SCREENS, edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
  { name: "linux-no-login", platform: "linux", bridge: "0", tray: "1", screens: ["welcome", "wrap"], edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
  { name: "linux-no-tray", platform: "linux", bridge: "1", tray: "0", screens: ["where", "wrap", "setup"], edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
];
/** Start at Login named on the welcome page's line for step 04, in the languages captured. */
const START_AT_LOGIN_WORDS = /Start at login|登录时启动/;
/** What only a Mac has, in the languages captured: never on the Linux app's pages. */
const MAC_ONLY = /\bMacs?\b|macOS|menu.bar|Apple|xcode-select|菜单栏|访达/;
/** What a page with no tray host must not promise: the tray icon, or that closing keeps the app running. */
const NO_TRAY_WORDS = /system tray|系统托盘|系統匣|システムトレイ|closing the window doesn.t stop it|关掉窗口不会停止它|關掉視窗不會停止它|ウインドウを閉じても止まりません/;
/** What a page with no tray host says instead of the tray lines. */
const NO_TRAY_QUIT = /Closing the window quits Droppen|关掉窗口会退出 Droppen/;

/**
 * The desktop app's first-run guide and its server's setup page
 * (`?fixture=welcome`), as the app on each system shows them, from the
 * platform the server reports and the window's bridge: the welcome page names
 * the app's edition; the Linux app's pages never say Mac, macOS, the menu bar
 * or Apple's installer; step 04, and the welcome page's line for it, name
 * Start at Login only where the app offers it; and with no tray host the
 * pages promise neither the tray icon nor Open in Browser, and say that
 * closing the window quits. Captured: every screen on each system, in English
 * and Chinese.
 */
async function auditWelcome(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "welcome", id, actual, expected });
  for (const system of WELCOME_SYSTEMS) {
    for (const lang of ["en", "zh-CN"]) {
      for (const screen of system.screens) {
        await page.goto(`${base}ui-audit/index.html?fixture=welcome&screen=${screen}&platform=${system.platform}&bridge=${system.bridge}&tray=${system.tray}&lang=${lang}&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForSelector("[data-fixture-root] > *");
        const seen = await page.evaluate(() => ({
          text: document.querySelector("[data-fixture-root]")?.innerText ?? "",
          kicker: document.querySelector("[data-testid='welcome'] [data-label]")?.textContent ?? null,
          startAtLogin: document.querySelector("[data-testid='wrap-login']") !== null,
        }));
        const tag = lang === "en" ? "" : `-${lang}`;
        await snap(page, { path: `${out}/welcome-${screen}-${system.name}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
        results.push({ mode: "welcome", screen, system: system.name, lang, theme, viewport: view.name, kicker: seen.kicker, startAtLogin: seen.startAtLogin });
        const where = { screen, system: system.name, lang };
        if (system.platform === "linux" && MAC_ONLY.test(seen.text)) fail("welcome.mac-words", { ...where, said: seen.text.match(MAC_ONLY)[0] }, "no Mac, macOS, menu bar or Apple on the Linux app's pages");
        if (system.tray === "0" && NO_TRAY_WORDS.test(seen.text)) fail("welcome.no-tray-words", { ...where, said: seen.text.match(NO_TRAY_WORDS)[0] }, "no tray icon, or closing that keeps the app running, where there is no tray host");
        if (system.tray === "0" && screen === "wrap" && !NO_TRAY_QUIT.test(seen.text)) fail("welcome.no-tray-quit", { ...where }, "closing the window quits Droppen");
        if (screen === "welcome" && seen.kicker?.trim() !== system.edition[lang]) fail("welcome.edition", { ...where, kicker: seen.kicker }, system.edition[lang]);
        if (screen === "welcome" && START_AT_LOGIN_WORDS.test(seen.text) !== (system.bridge === "1")) fail("welcome.summary-start-at-login", { ...where, text: seen.text.match(START_AT_LOGIN_WORDS)?.[0] ?? null }, system.bridge === "1" ? "step 04's line names Start at Login" : "step 04's line does not name Start at Login");
        if (screen === "wrap" && seen.startAtLogin !== (system.bridge === "1")) fail("welcome.start-at-login", { ...where, shown: seen.startAtLogin }, system.bridge === "1" ? "Start at Login, which the app offers" : "no Start at Login, which the app does not offer");
      }
    }
  }
  await page.close();
}

/** Settings → Desktop app (`?fixture=desktop-app`), on each system and in each Start at Login state. */
const DESKTOP_APP_CASES = [
  { name: "darwin-on", platform: "darwin", tray: "1", state: "on" },
  { name: "darwin-off", platform: "darwin", tray: "1", state: "off" },
  { name: "darwin-approval", platform: "darwin", tray: "1", state: "approval" },
  { name: "darwin-failed", platform: "darwin", tray: "1", state: "failed" },
  { name: "linux-on", platform: "linux", tray: "1", state: "on" },
  { name: "linux-no-tray", platform: "linux", tray: "0", state: "on" },
  { name: "linux-translocated", platform: "linux", tray: "1", state: "translocated" },
  { name: "linux-no-login", platform: "linux", tray: "1", state: "no-login" },
];
/** Start at Login is on for these; off for the rest (a failed turn-on leaves it off). */
const DESKTOP_APP_ON = new Set(["on", "approval"]);
const DESKTOP_APP_OPEN = { en: "Open in Browser", "zh-CN": "在浏览器中打开" };

/**
 * The app window's Settings → Desktop app section
 * (`?fixture=desktop-app`), as each system and Start at Login state shows it:
 * Open in Browser always; Start at Login with the app's own state, the Login
 * Items line when macOS waits for approval, and no row where the app offers
 * none. Desktop width only: the section is a settings page, never a phone's.
 * Captured: every case in English and Chinese, in each theme.
 */
async function auditDesktopApp(theme, view, context) {
  if (view.name !== "desktop") return;
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "desktop-app", id, actual, expected });
  for (const one of DESKTOP_APP_CASES) {
    for (const lang of ["en", "zh-CN"]) {
      await page.goto(`${base}ui-audit/index.html?fixture=desktop-app&platform=${one.platform}&tray=${one.tray}&state=${one.state}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root] [data-testid='desktop-app-section']");
      const seen = await page.evaluate(() => {
        const section = document.querySelector("[data-testid='desktop-app-section']");
        const toggle = document.querySelector("[data-testid='desktop-start-at-login']");
        const rect = (element) => {
          if (!element) return null;
          const r = element.getBoundingClientRect();
          return { x: +r.x.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
        };
        return {
          text: section?.innerText ?? "",
          open: document.querySelector("[data-testid='desktop-open-in-browser'] button")?.textContent?.trim() ?? null,
          loginRow: document.querySelector("[data-testid='desktop-start-at-login-row']") !== null,
          checked: toggle?.getAttribute("aria-checked") ?? null,
          blocked: toggle?.getAttribute("aria-disabled") ?? null,
          openRow: rect(document.querySelector("[data-audit-row='desktop-open']")),
          loginGeometry: rect(document.querySelector("[data-audit-row='desktop-login']")),
          button: rect(document.querySelector("[data-testid='desktop-open-in-browser'] button")),
        };
      });
      const tag = lang === "en" ? "" : `-${lang}`;
      await snap(page, { path: `${out}/desktop-app-${one.name}${tag}-${theme}.png`, animations: "disabled" });
      results.push({ mode: "desktop-app", ...one, lang, theme, ...seen });
      const where = { case: one.name, lang };
      const wantsLogin = one.state !== "no-login";
      if (seen.open !== DESKTOP_APP_OPEN[lang]) fail("desktop-app.open", { ...where, open: seen.open }, DESKTOP_APP_OPEN[lang]);
      if (seen.loginRow !== wantsLogin) fail("desktop-app.login-row", { ...where, shown: seen.loginRow }, wantsLogin ? "the Start at Login row" : "no Start at Login row");
      if (wantsLogin && seen.checked !== String(DESKTOP_APP_ON.has(one.state))) fail("desktop-app.checked", { ...where, checked: seen.checked }, String(DESKTOP_APP_ON.has(one.state)));
      if (seen.blocked !== (one.state === "translocated" ? "true" : null)) fail("desktop-app.blocked", { ...where, blocked: seen.blocked }, one.state === "translocated" ? "a blocked switch" : "an enabled switch");
      if (one.state === "approval" && !/Allow Droppen in Login Items|在登录项里允许 Droppen/.test(seen.text)) fail("desktop-app.approval", { ...where }, "the Login Items line");
      if (one.state === "failed" && !/Allow Droppen in Login Items|在登录项里允许 Droppen/.test(seen.text)) fail("desktop-app.failed", { ...where }, "the Login Items line");
      if (one.state === "translocated" && !/Move Droppen to Applications first|先把 Droppen 移到/.test(seen.text)) fail("desktop-app.translocated", { ...where }, "the move note");
      if (!wantsLogin && /Start Droppen at login|登录时启动 Droppen/.test(seen.text)) fail("desktop-app.no-login", { ...where }, "no Start at Login where the app offers none");
      // The shared skeleton's measurements (docs/ui-spec.md §3/§4): 28px
      // actions, 56px rows with a hint, both rows on the same column edges.
      if (seen.button?.h !== 28) fail("desktop-app.button", { ...where, button: seen.button }, "a 28px action");
      if (!seen.openRow || seen.openRow.h < 56) fail("desktop-app.row", { ...where, row: seen.openRow }, "a 56px row with its hint");
      if (seen.loginGeometry && seen.openRow && (seen.loginGeometry.x !== seen.openRow.x || seen.loginGeometry.w !== seen.openRow.w)) {
        fail("desktop-app.columns", { ...where, open: seen.openRow, login: seen.loginGeometry }, "the same label/control column edges");
      }
    }
  }
  await page.close();
}

/** The places where the app cannot update itself, as its update page says them (`?fixture=updates`). */
const UPDATE_PLACES = [
  { place: "translocated", linux: false },
  { place: "notABundle", linux: false },
  { place: "notWritable", linux: true },
  { place: "package", linux: true },
];
/** The Mac's way out of a place, in the app's languages: never on a Linux place's line. */
const MOVE_TO_APPLICATIONS = /Applications|应用程序|應用程式|アプリケーション/;

/**
 * The desktop app's update page where the app cannot update itself
 * (`?fixture=updates`): each place has its line, in each of the app's
 * languages, and no check to offer; Linux's places (an AppImage in a folder
 * this user cannot write, and the .deb) never point at Applications, and
 * each has a line of its own, not the Mac's or the generic one.
 */
async function auditUpdates(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "updates", id, actual, expected });
  for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
    const lines = new Map();
    for (const { place, linux } of UPDATE_PLACES) {
      await page.goto(`${base}ui-audit/index.html?fixture=updates&place=${place}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root] > *");
      const seen = await page.evaluate(() => ({
        line: document.querySelector("[data-testid='updates-place']")?.textContent ?? null,
        check: document.querySelector("[data-testid='updates-check']") !== null,
      }));
      const tag = lang === "en" ? "" : `-${lang}`;
      await snap(page, { path: `${out}/updates-${place}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
      results.push({ mode: "updates", place, lang, theme, viewport: view.name, line: seen.line });
      const where = { place, lang };
      if (!seen.line) fail("updates.place-line", where, "a line saying why it cannot update here");
      if (seen.check) fail("updates.no-check", where, "no check offered where the app cannot update");
      if (linux && MOVE_TO_APPLICATIONS.test(seen.line ?? "")) fail("updates.linux-words", { ...where, line: seen.line }, "no Applications folder on Linux");
      lines.set(place, seen.line);
    }
    if (lines.get("notWritable") === lines.get("translocated") || lines.get("package") === lines.get("notABundle"))
      fail("updates.own-lines", { lang, lines: Object.fromEntries(lines) }, "Linux's places say their own lines");
  }

  // Framed single-column layout audit across core update states + web fallback.
  for (const preset of ["ready", "idle", "downloading", "problem-signature", "web"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=updates&preset=${preset}&lang=en&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root] [data-settings-page]");
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));

    const visuals = await inspectVisualInvariants(page, { skipFormControls: true });
    if (visuals.invalidRadiusShadow.length > 0) {
      fail(`updates.v1-v2.${preset}`, visuals.invalidRadiusShadow, "all corners on ladder/concentric and no non-token shadows");
    }
    if (visuals.invalidBorderW.length > 0) {
      fail(`updates.v3.${preset}`, visuals.invalidBorderW, "borders stay 1px");
    }
    if (visuals.invalidColor.length > 0) {
      fail(`updates.v4-v5.${preset}`, visuals.invalidColor, "non-neutral colors stay inside signal containers");
    }

    const layout = await page.evaluate(({ isMobile }) => {
      const round = (n) => +n.toFixed(1);
      const root = document.querySelector("[data-fixture-root]");
      const canvas = root?.querySelector("[data-canvas]");
      const pageEl = root?.querySelector("[data-settings-page]");
      const col = root?.querySelector("[data-settings-column]");
      const canvasRect = canvas?.getBoundingClientRect() ?? null;
      const colRect = col?.getBoundingClientRect() ?? null;
      const boxes = [...(col?.querySelectorAll("[data-settings-group-box]") ?? [])].map((box) => {
        const st = getComputedStyle(box);
        const r = box.getBoundingClientRect();
        return {
          section: box.closest("[data-testid]")?.getAttribute("data-testid") ?? null,
          left: round(r.left),
          right: round(r.right),
          width: round(r.width),
          radius: st.borderTopLeftRadius,
          borderWidth: st.borderTopWidth,
          shadow: st.boxShadow,
        };
      });
      const control = col?.querySelector('[data-testid="updates-state"] [data-setting-control]');
      const stateBox = col?.querySelector('[data-testid="updates-state"] [data-settings-group-box]');
      const ctrlEdge = (() => {
        if (!control || !stateBox) return null;
        const buttons = [...control.querySelectorAll("button")].filter((b) => b.getBoundingClientRect().width > 0);
        if (buttons.length === 0) return null;
        const sb = stateBox.getBoundingClientRect();
        const rightMost = Math.max(...buttons.map((b) => b.getBoundingClientRect().right));
        const expectedRight = sb.right - (parseFloat(getComputedStyle(stateBox).borderRightWidth) || 0) - (isMobile ? 12 : 16);
        return {
          rightMost: round(rightMost),
          expectedRight: round(expectedRight),
          delta: round(Math.abs(rightMost - expectedRight)),
        };
      })();
      return {
        sheetCount: root?.querySelectorAll("[data-sheet]").length ?? 0,
        regmarkCount: root?.querySelectorAll("[data-regmark]").length ?? 0,
        labelCapsCount: root?.querySelectorAll(".label-caps").length ?? 0,
        docOverflow: round(document.documentElement.scrollWidth - window.innerWidth),
        pageOverflow: pageEl ? round(pageEl.scrollWidth - pageEl.clientWidth) : 0,
        col: colRect && canvasRect
          ? {
              width: round(colRect.width),
              insetLeft: round(colRect.left - canvasRect.left),
              insetRight: round(canvasRect.right - colRect.right),
              centerDelta: round(Math.abs((colRect.left - canvasRect.left) - (canvasRect.right - colRect.right))),
            }
          : null,
        boxes,
        ctrlEdge,
      };
    }, { isMobile: view.name === "mobile" });

    results.push({ mode: "updates-layout", preset, theme, viewport: view.name, ...layout });
    if (layout.sheetCount !== 0 || layout.regmarkCount !== 0) {
      fail(`updates.no-sheet-regmark.${preset}`, { sheetCount: layout.sheetCount, regmarkCount: layout.regmarkCount }, "0 [data-sheet] and 0 [data-regmark]");
    }
    if (layout.labelCapsCount !== 0) {
      fail(`updates.no-label-caps.${preset}`, layout.labelCapsCount, "0 .label-caps elements");
    }
    if (layout.docOverflow > 1 || layout.pageOverflow > 1) {
      fail(`updates.no-overflow.${preset}`, { docOverflow: layout.docOverflow, pageOverflow: layout.pageOverflow }, "0 horizontal overflow");
    }
    if (!layout.col) {
      fail(`updates.column.${preset}`, null, "SettingsPage 60rem centered column present");
    } else if (view.name === "desktop") {
      if (Math.abs(layout.col.width - 960) > 1 || layout.col.centerDelta > 1.5) {
        fail(`updates.column-width.${preset}`, layout.col, "centered 60rem (960px) column matching Settings");
      }
    } else if (layout.col.insetLeft < 11 || layout.col.insetRight < 11 || layout.col.centerDelta > 1.5) {
      fail(`updates.column-mobile.${preset}`, layout.col, "centered mobile column with 12px horizontal padding matching Settings");
    }
    const expectedBoxes = preset === "web" ? 1 : 3;
    if (layout.boxes.length !== expectedBoxes) {
      fail(`updates.group-boxes.${preset}`, layout.boxes.length, `${expectedBoxes} framed group boxes`);
    }
    for (const b of layout.boxes) {
      if (b.radius !== "6px" || b.borderWidth !== "1px" || b.shadow !== "none") {
        fail(`updates.group-box-style.${preset}.${b.section}`, b, "rounded-md (6px), 1px border, flat (no shadow)");
      }
      if (layout.boxes.length > 1 && (Math.abs(b.left - layout.boxes[0].left) > 1 || Math.abs(b.right - layout.boxes[0].right) > 1)) {
        fail(`updates.group-box-edges.${preset}.${b.section}`, b, "all group boxes share identical left/right edges");
      }
    }
    if (view.name === "desktop" && ["ready", "idle", "problem-signature"].includes(preset)) {
      if (!layout.ctrlEdge || layout.ctrlEdge.delta > 1.5) {
        fail(`updates.control-right-edge.${preset}`, layout.ctrlEdge, "desktop status action controls flush to status group box right edge (V7)");
      }
    }
  }
  await page.close();
}

  return {
    auditLive,
    auditCloudBar,
    auditCatchUp,
    auditConnectionLog,
    auditWelcome,
    auditDesktopApp,
    auditUpdates,
  };
}
