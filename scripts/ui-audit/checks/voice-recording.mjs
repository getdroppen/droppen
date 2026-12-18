import { AUDIT_LANGS, inspectVisualInvariants } from "../lib/invariants.mjs";

/** The recording modal's states (`?fixture=voice-recording&state=`), and the ones whose footer is "close" and "record again". */
const STATES = ["starting", "recording", "ending", "transcribing", "failed", "denied"];
const FAILED = new Set(["failed", "denied"]);

// Runs in the page.
function measureVoiceRecording() {
  const dialog = document.querySelector("[data-voice-dialog]");
  const rect = (el) => el?.getBoundingClientRect() ?? null;
  const box = (el) => {
    const r = rect(el);
    return r && { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height };
  };
  const type = (el) => {
    if (!el) return null;
    const style = getComputedStyle(el);
    return { size: style.fontSize, weight: style.fontWeight, mono: /mono/i.test(style.fontFamily) };
  };
  const secondary = dialog.querySelector("[data-voice-discard], [data-voice-close]");
  const primary = dialog.querySelector("[data-voice-stop], [data-voice-again]");
  const close = dialog.querySelector("[data-voice-cancel]");
  const canvas = dialog.querySelector("[data-voice-waveform] canvas");
  const meter = dialog.querySelector("[data-voice-meter]");
  // Under the header: the status line, the waveform, the hint and the footer.
  const content = dialog.children[1];
  const padded = (el) => {
    const style = getComputedStyle(el);
    return el.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  };
  let inked = false;
  if (canvas?.width && canvas.height) {
    const pixels = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    for (let i = 3; i < pixels.length && !inked; i += 4) inked = pixels[i] > 0;
  }
  const ending = dialog.querySelector("[data-voice-ending]");
  return {
    dialog: box(dialog),
    header: box(close?.parentElement),
    close: box(close),
    secondary: box(secondary),
    primary: box(primary),
    secondaryKind: secondary?.hasAttribute("data-voice-discard") ? "cancel" : secondary ? "close" : null,
    primaryKind: primary?.hasAttribute("data-voice-stop") ? "stop" : primary ? "again" : null,
    secondaryText: secondary?.textContent?.trim() ?? null,
    buttonType: [type(secondary), type(primary)],
    focus: document.activeElement === primary,
    waveform: canvas ? { height: rect(canvas.parentElement).height, width: rect(canvas).width, room: padded(content), inked } : null,
    meter: meter ? { height: rect(meter).height, border: getComputedStyle(meter).borderTopWidth } : null,
    status: type(content.firstElementChild?.querySelector(":scope > span:not([data-signal]):not([data-voice-clock])") ?? null),
    clock: type(dialog.querySelector("[data-voice-clock]")),
    hint: type(content.querySelector(":scope > p")),
    ending: ending ? ending.closest("[data-signal]")?.getAttribute("data-signal") ?? "none" : null,
    notice: dialog.querySelector("[data-voice-notice]")?.getAttribute("data-voice-notice") ?? null,
    overflow: [dialog, ...dialog.querySelectorAll("*")]
      .filter((el) => el.scrollWidth > el.clientWidth + 1 && getComputedStyle(el).overflowX !== "visible")
      .map((el) => el.outerHTML.slice(0, 90)),
    window: { width: innerWidth, height: innerHeight },
  };
}

/**
 * The recording modal (`?fixture=voice-recording`) in each state and each
 * language the app ships: V1–V4 over the dialog and its backdrop; a centred
 * dialog at most 26rem wide on a desktop, a full-width sheet along the bottom
 * on a phone (44px header, 36px ×); the footer's two buttons side by side,
 * both 44px and sans 14px / 500, the secondary (cancel, or close after a
 * failure) on the left and the primary (stop, or record again) filling the
 * rest, with the focus; the 64px waveform painted across the content, blank
 * while the microphone is asked for; the last 15 s marked as a warn signal;
 * nothing clipped sideways; no English left on a translated page. With less
 * motion asked for, the 8px level bar in its place.
 */
export function createVoiceRecordingCheck({ base, out, results, failures, snap }) {
  return async function auditVoiceRecording(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "voice-recording", theme, viewport: view.name };
    const fail = (id, actual, expected) => failures.push({ ...scope, id: `voice-recording.${id}`, actual, expected });
    const phone = view.name === "mobile";
    const visit = async (state, lang) => {
      await page.goto(`${base}ui-audit/index.html?fixture=voice-recording&state=${state}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-voice-dialog]");
      await page.waitForFunction(() => {
        const popup = document.querySelector("[data-voice-dialog]");
        return popup && getComputedStyle(popup).opacity === "1" && !popup.hasAttribute("data-starting-style");
      });
      // A frame or two for the canvas.
      await page.waitForTimeout(150);
      const visuals = await inspectVisualInvariants(page, { extraSelectors: ["[data-voice-dialog]", "[data-voice-backdrop]"] });
      const m = await page.evaluate(measureVoiceRecording);
      return { visuals, m };
    };
    try {
      for (const lang of AUDIT_LANGS) {
        for (const state of STATES) {
          const { visuals, m } = await visit(state, lang);
          const where = { state, lang };
          results.push({ ...scope, ...where, visuals, ...m });
          if (visuals.invalidRadiusShadow.length) fail("V1-V2", { ...where, found: visuals.invalidRadiusShadow.slice(0, 3) }, "V1/V2: corners on the ladder and concentric, shadows from the tokens");
          if (visuals.invalidBorderW.length) fail("V3", { ...where, found: visuals.invalidBorderW.slice(0, 3) }, "1px rules");
          if (visuals.invalidColor.length) fail("V4", { ...where, found: visuals.invalidColor.slice(0, 3) }, "colour only on signals");

          const { dialog: d, window: v } = m;
          if (phone) {
            if (Math.round(d.width) !== v.width || Math.abs(d.bottom - v.height) > 1) fail("sheet", { ...where, dialog: d }, "a full-width sheet along the bottom");
            if (m.header.height < 44 || Math.round(m.close.width) !== 36 || Math.round(m.close.height) !== 36) fail("sheet-header", { ...where, header: m.header.height, close: m.close }, "a 44px header with a 36px ×");
          } else if (Math.abs(d.left + d.width / 2 - v.width / 2) > 1 || d.width > 26 * 16 + 1) {
            fail("dialog", { ...where, dialog: d }, "a centred dialog, at most 26rem wide");
          }

          const failed = FAILED.has(state);
          const expected = failed ? ["close", "again"] : ["cancel", "stop"];
          if (m.secondaryKind !== expected[0] || m.primaryKind !== expected[1]) fail("buttons", { ...where, found: [m.secondaryKind, m.primaryKind] }, expected.join(" + "));
          if (m.secondary && m.primary) {
            const [s, p] = [m.secondary, m.primary];
            if (Math.round(s.height) !== 44 || Math.round(p.height) !== 44) fail("button-height", { ...where, heights: [s.height, p.height] }, "44px");
            if (s.right > p.left || Math.abs(s.top - p.top) > 1 || p.width <= s.width) fail("button-order", { ...where, secondary: s, primary: p }, "the secondary on the left, the primary filling the rest of the row");
            if (m.buttonType.some((t) => !t || t.size !== "14px" || t.weight !== "500" || t.mono)) fail("button-type", { ...where, found: m.buttonType }, "sans 14px / 500");
          }
          if (!m.focus) fail("focus", where, "the focus on the primary");
          if (lang !== "en" && ["cancel", "close"].includes(m.secondaryText)) fail("translated", { ...where, text: m.secondaryText }, "the footer in the page's language");

          if (failed) {
            if (m.notice !== (state === "denied" ? "denied" : "invalid_key")) fail("notice", { ...where, notice: m.notice }, "the failure said in the modal");
          } else {
            const w = m.waveform;
            if (!w || Math.round(w.height) !== 64 || Math.abs(w.width - w.room) > 1) fail("waveform", { ...where, waveform: w }, "a 64px waveform across the content");
            else if (w.inked !== (state !== "starting")) fail("waveform-painted", { ...where, inked: w.inked }, state === "starting" ? "blank while the microphone is asked for" : "the bars painted");
            if (!m.status || m.status.size !== "12px") fail("status", { ...where, found: m.status }, "a 12px status line");
            if (!m.hint || m.hint.size !== "12px") fail("hint", { ...where, found: m.hint }, "a 12px line under the waveform");
            if (state === "recording" || state === "ending") {
              if (!m.clock || m.clock.size !== "14px" || !m.clock.mono) fail("clock", { ...where, found: m.clock }, "mono 14px time");
            }
            if (state === "ending" && m.ending !== "warn") fail("ending", { ...where, ending: m.ending }, "the time left as a warn signal");
            if (state !== "ending" && m.ending !== null) fail("ending", { ...where, ending: m.ending }, "the time left only in the last 15 s");
          }
          if (m.overflow.length) fail("overflow", { ...where, found: m.overflow.slice(0, 3) }, "nothing clipped sideways");
          await snap(page, { path: `${out}/voice-recording-${state}${lang === "en" ? "" : `-${lang}`}-${theme}-${view.name}.png`, animations: "disabled" });
        }
      }

      await page.emulateMedia({ reducedMotion: "reduce" });
      const { visuals, m } = await visit("recording", "en");
      results.push({ ...scope, state: "recording", motion: "reduce", visuals, ...m });
      if (visuals.invalidColor.length) fail("reduced.V4", { found: visuals.invalidColor.slice(0, 3) }, "colour only on signals");
      if (m.waveform || !m.meter || Math.round(m.meter.height) !== 8 || m.meter.border !== "1px") fail("reduced", { waveform: m.waveform, meter: m.meter }, "the 8px level bar with a 1px rule, no waveform");
      await snap(page, { path: `${out}/voice-recording-reduced-${theme}-${view.name}.png`, animations: "disabled" });
    } finally {
      await page.close();
    }
  };
}
