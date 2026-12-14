import { AUDIT_LANGS, inspectVisualInvariants } from "../lib/invariants.mjs";

const headings = { en: "MCP servers", "zh-CN": "MCP 服务器", "zh-TW": "MCP 伺服器", ja: "MCP サーバー" };

function measureMcp() {
  const all = (selector) => [...document.querySelectorAll(selector)];
  const overflow = all(
    "[data-mcp-section], [data-mcp-header], ul, li, [data-list-summary], [data-list-details], [data-mcp-tools], [role=menu], [role=dialog], [data-mcp-modal]",
  ).filter((el) => el.scrollWidth > el.clientWidth + 1 || el.getBoundingClientRect().left < -1 ||
    el.getBoundingClientRect().right > innerWidth + 1).map((el) => el.outerHTML.slice(0, 90));
  return {
    overflow,
    heading: document.querySelector("h2")?.textContent,
    failures: document.querySelector("[data-section-signals]")?.textContent,
    actions: all("[data-mcp-check], [data-mcp-menu], [role=switch]").map((el) => el.getBoundingClientRect().height),
    expanded: all("[data-list-details]:not([hidden])").length,
    rows: all("ul > li[data-mcp-server]").length,
    primary: all('[data-variant="primary"]').length,
    items: all('[role="menuitem"]').length,
    agentOptions: all("[data-mcp-agent-option]").map((el) => el.getAttribute("data-mcp-agent-option")),
  };
}

export function createMcpCheck({ base, out, results, failures, snap }) {
  return async function auditMcp(theme, view, context) {
    const page = await context.newPage();
    const scope = { fixture: "mcp", theme, viewport: view.name };
    const visit = async (mode, lang) => {
      await page.goto(`${base}ui-audit/index.html?fixture=mcp&theme=${theme}&lang=${lang}&mode=${mode}`);
      await page.waitForSelector(mode === "empty" ? "[data-mcp-empty]" : "[data-mcp-server]");
      await page.evaluate(() => document.fonts.ready);
    };
    const capture = async (state, lang) => {
      const fail = (rule, actual, expected) => failures.push({ ...scope, id: `mcp.${state}.${lang}.${rule}`, actual, expected });
      const visuals = await inspectVisualInvariants(page, {
        extraSelectors: ["[role=menu]", "[role=dialog]"],
        signalSelector: "[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color],[data-variant='danger']",
      });
      const m = await page.evaluate(measureMcp);
      results.push({ ...scope, state, lang, visuals, ...m });
      for (const [rule, errors] of Object.entries(visuals)) {
        if (errors.length) fail(rule, errors.slice(0, 3), "no visual violations");
      }
      const rows = state === "empty" ? 0 : 3;
      const expanded = { rows: 0, expanded: 2, diagnostic: 1, menu: 1, edit: 0, empty: 0 }[state];
      if (m.expanded !== expanded) fail("expanded", m.expanded, expanded);
      if (m.rows !== rows) fail("rows", m.rows, rows);
      if (m.heading !== headings[lang]) fail("heading", m.heading, headings[lang]);
      const expectedPrimary = state === "edit" ? 2 : 1;
      if (m.primary !== expectedPrimary) fail("primary", m.primary, state === "edit" ? "Add + Save buttons" : "one Add button");
      if (rows ? !/\b1\b/.test(m.failures) : m.failures) fail("signal", m.failures, "count only enabled failures");
      if (m.overflow.length) fail("overflow", m.overflow, "no horizontal overflow");
      if (m.actions.length !== rows * 3 || m.actions.some((h) => h < 28)) fail("actions", m.actions, "three controls per row ≥28px");
      if (state === "menu" && m.items !== 2) fail("menu", m.items, "Edit and Delete");
      if (state === "edit" && !["claude", "codex", "agy", "bub"].every((id) => m.agentOptions.includes(id))) {
        fail("agentOptions", m.agentOptions, "claude, codex, agy, bub checkboxes");
      }
      await snap(page, { path: `${out}/mcp-${state}-${lang}-${theme}-${view.name}.png` });
    };
    try {
      const expand = (id) => page.locator(`[data-mcp-server="${id}"] [data-list-summary] button[aria-controls]`).click();
      for (const lang of AUDIT_LANGS) {
        await visit("long", lang);
        if (lang === "en") await capture("rows", lang);
        await expand("example-docs");
        await page.waitForSelector("[data-mcp-tools]");
        await expand("local-repo-tools");
        await capture("expanded", lang);
      }
      await visit("error", "en");
      await expand("example-docs");
      await page.locator("[data-mcp-server=example-docs] [data-mcp-diagnostic]").click();
      await page.waitForSelector("[data-mcp-check-error]");
      await capture("diagnostic", "en");
      await page.locator("[data-mcp-menu]").first().click();
      await page.waitForSelector('[role="menu"]:not([data-starting-style])');
      await capture("menu", "en");
      await visit("mixed", "en");
      await page.locator('[data-mcp-menu="local-repo-tools"]').click();
      await page.waitForSelector('[data-mcp-edit="local-repo-tools"]');
      await page.locator('[data-mcp-edit="local-repo-tools"]').click();
      await page.waitForSelector('[data-mcp-modal="edit"]');
      await capture("edit", "en");
      await visit("empty", "en");
      await capture("empty", "en");
    } finally {
      await page.close();
    }
  };
}
