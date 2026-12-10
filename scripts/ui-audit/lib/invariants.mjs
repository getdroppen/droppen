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
 * Measure V1–V5 visual invariants (square corners, no drop shadows, 1px borders,
 * signal-gated non-neutral colour) on visible DOM nodes inside `rootSelector`
 * plus any portalled `extraSelectors`.
 */
export function inspectVisualInvariants(
  page,
  {
    rootSelector = "[data-fixture-root]",
    fallbackBody = true,
    extraSelectors = [],
    skipFormControls = false,
    signalSelector = "[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]",
    checkLeftBorder = true,
  } = {},
) {
  return page.evaluate(
    ({ rootSelector, fallbackBody, extraSelectors, skipFormControls, signalSelector, checkLeftBorder }) => {
      const root = document.querySelector(rootSelector) ?? (fallbackBody ? document.body : null);
      const roots = [...(root ? [root] : []), ...extraSelectors.flatMap((sel) => [...document.querySelectorAll(sel)])];
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const isFormControl = (e) => e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox");
      const all = roots
        .flatMap((r) => [r, ...r.querySelectorAll("*")])
        .filter((e) => {
          const r = e.getBoundingClientRect();
          return checkLeftBorder ? r.width > 0 && r.height > 0 : r.width > 0;
        });
      const invalidRadiusShadow = all
        .filter((e) => !e.closest("[data-shape]") && !(skipFormControls && isFormControl(e)))
        .map((e) => {
          const st = getComputedStyle(e);
          return {
            tag: e.tagName,
            id: e.getAttribute("data-testid") ?? e.getAttribute("data-event"),
            text: (e.textContent ?? "").trim().slice(0, 32),
            radius: st.borderRadius,
            shadow: st.boxShadow,
          };
        })
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow)));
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
      return { invalidRadiusShadow, invalidBorderW, invalidColor };
    },
    { rootSelector, fallbackBody, extraSelectors, skipFormControls, signalSelector, checkLeftBorder },
  );
}

/** Everything measured on one page load. */
export async function measure(page) {
  return page.evaluate(() => {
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
    const root = document.querySelector("[data-audit-row]")?.closest("body") ?? document.body;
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
    const visible = (e) => e && e.getBoundingClientRect().width > 0;
    const borders = [...root.querySelectorAll("button,input,[role=tab],[role=listbox],[role=option]")]
      .filter(visible)
      .map((e) => ({ tag: e.tagName, radius: getComputedStyle(e).borderRadius, shadow: getComputedStyle(e).boxShadow }))
      .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !x.shadow.includes("inset")));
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
      invalidBorders: borders,
    };
  });
}
