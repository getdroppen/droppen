// Unit tests for `web/src/lib/cn.ts` custom font-size registration (`text-ui`,
// `text-transcript`), precompiled table freshness, single-entry import guard,
// and composer bottom-bar chip baseline style parity.
import * as React from "react";
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import test, { after, afterEach } from "node:test";
import { fileURLToPath } from "node:url";
import { cn as stockCn } from "cn";
import { build as buildCnTables } from "cn/build";
import cnConfig from "../cn.config.mjs";
import { cn } from "../src/lib/cn.js";
import { installJsdom } from "./jsdom.js";

const webDir = fileURLToPath(new URL("..", import.meta.url));
const srcDir = path.join(webDir, "src");

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { AgentSelect } = await import("../src/features/sessions/agent-select.js");
const { cliGlyph } = await import("../src/components/source-icon.js");
const { ComposerEffortChip, ComposerModelChip } = await import("../src/features/sessions/composer-model-picker.js");
const { ComposerPermissionChip } = await import("../src/features/sessions/permission-chip.js");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  await i18n.changeLanguage("en");
});

async function render(node: React.ReactNode): Promise<void> {
  await act(async () => root?.unmount());
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

function tokens(value: string): Set<string> {
  return new Set(value.trim().split(/\s+/).filter(Boolean));
}

function listTsFiles(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    const full = path.join(dir, name);
    if (statSync(full).isDirectory()) out.push(...listTsFiles(full));
    else if (full.endsWith(".ts") || full.endsWith(".tsx")) out.push(full);
  }
  return out;
}

test("cn keeps custom font-size tokens alongside text color classes in either order", () => {
  assert.deepEqual(tokens(cn("text-ui text-fg")), new Set(["text-ui", "text-fg"]));
  assert.deepEqual(tokens(cn("text-fg text-ui")), new Set(["text-fg", "text-ui"]));
  assert.deepEqual(tokens(cn("text-ui text-muted")), new Set(["text-ui", "text-muted"]));
  assert.deepEqual(tokens(cn("text-muted text-ui")), new Set(["text-muted", "text-ui"]));
  assert.deepEqual(tokens(cn("text-transcript text-muted")), new Set(["text-transcript", "text-muted"]));
  assert.deepEqual(tokens(cn("text-muted text-transcript")), new Set(["text-muted", "text-transcript"]));
  assert.deepEqual(tokens(cn("text-2xs text-fg")), new Set(["text-2xs", "text-fg"]));
  assert.deepEqual(tokens(cn("text-3xs text-muted")), new Set(["text-3xs", "text-muted"]));
});

test("cn resolves font-size and line-height conflicts with custom font-size tokens", () => {
  assert.equal(cn("text-ui text-xs"), "text-xs");
  assert.equal(cn("text-xs text-ui"), "text-ui");
  assert.equal(cn("text-ui text-2xs"), "text-2xs");
  assert.equal(cn("text-2xs text-ui"), "text-ui");
  assert.equal(cn("text-ui text-[13px]"), "text-[13px]");
  assert.equal(cn("text-transcript text-sm"), "text-sm");
  assert.equal(cn("text-sm text-transcript"), "text-transcript");
  assert.equal(cn("leading-5 text-ui"), "text-ui");
  assert.deepEqual(tokens(cn("text-ui leading-5")), new Set(["text-ui", "leading-5"]));
});

test("precompiled cn tables match cn.config.mjs without CSS spillover", async () => {
  const tmpDir = mkdtempSync(path.join(os.tmpdir(), "cn-tables-check-"));
  try {
    const result = await buildCnTables({
      cwd: webDir,
      config: "cn.config.mjs",
      full: true,
      css: false,
      out: path.join(tmpDir, "cn-tables.ts"),
    });
    assert.deepEqual(result.cssFiles, [], "precompiled build must not ingest @theme scales outside cn.config.mjs");
    const committed = readFileSync(path.join(srcDir, "lib/cn-tables.ts"), "utf8");
    assert.equal(
      committed,
      result.source,
      "web/src/lib/cn-tables.ts is stale; regenerate with `pnpm --filter @droppen/web gen:cn`",
    );
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
});

function stripJsComments(source: string): string {
  return source.replace(/\/\*[\s\S]*?\*\//g, "").replace(/\/\/[^\n]*/g, "");
}

const DIRECT_CN_IMPORT_RE =
  /\bfrom\s*["']cn(?:\/[^"']*)?["']|\bimport\s*\(\s*["']cn(?:\/[^"']*)?["']|\bimport\s+["']cn(?:\/[^"']*)?["']/;

function hasDirectCnImport(source: string): boolean {
  return DIRECT_CN_IMPORT_RE.test(stripJsComments(source));
}

function extractThemeTextTokens(css: string): string[] {
  const themeStart = css.indexOf("@theme");
  assert.notEqual(themeStart, -1, "web/src/index.css must declare @theme");
  const openBrace = css.indexOf("{", themeStart);
  assert.notEqual(openBrace, -1, "@theme must open a block");
  let depth = 0;
  let closeBrace = -1;
  for (let i = openBrace; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}") {
      depth--;
      if (depth === 0) {
        closeBrace = i;
        break;
      }
    }
  }
  assert.notEqual(closeBrace, -1, "@theme block must close");
  const block = css.slice(openBrace + 1, closeBrace).replace(/\/\*[\s\S]*?\*\//g, "");
  const names = new Set<string>();
  for (const match of block.matchAll(/--text-([a-zA-Z0-9-]+)\s*:/g)) {
    const raw = match[1]!;
    if (raw.includes("--")) continue;
    names.add(raw);
  }
  return [...names].sort();
}

test("every @theme --text-* token in index.css is recognized by stock cn or registered in cn.config.mjs", () => {
  const css = readFileSync(path.join(srcDir, "index.css"), "utf8");
  const themeTokens = extractThemeTextTokens(css);
  assert.ok(themeTokens.includes("ui"), "expected --text-ui in @theme");
  assert.ok(themeTokens.includes("transcript"), "expected --text-transcript in @theme");

  const registered = new Set(cnConfig.extend?.theme?.text ?? []);
  for (const name of themeTokens) {
    const cls = `text-${name}`;
    const recognizedByStock = tokens(stockCn(`${cls} text-fg`)).has(cls);
    assert.ok(
      recognizedByStock || registered.has(name),
      `--text-${name} in web/src/index.css is not recognized by default cn; register "${name}" in web/cn.config.mjs and run \`pnpm --filter @droppen/web gen:cn\``,
    );
    assert.deepEqual(
      tokens(cn(`${cls} text-fg`)),
      new Set([cls, "text-fg"]),
      `cn must keep ${cls} alongside text-fg`,
    );
    assert.equal(
      cn(`${cls} text-[13px]`),
      "text-[13px]",
      `cn must treat ${cls} as a font-size utility that yields to a later font-size`,
    );
  }
});

test("web/src imports cn exclusively through @/lib/cn", () => {
  // Self-check multiline, dynamic, side-effect, and re-export forms.
  assert.equal(hasDirectCnImport('import {\n  cn,\n} from "cn";'), true, "catches multiline import from cn");
  assert.equal(hasDirectCnImport('const m = await import("cn");'), true, "catches dynamic import(\"cn\")");
  assert.equal(hasDirectCnImport('const m = await import(\n  "cn/config"\n);'), true, "catches multiline dynamic subpath import");
  assert.equal(hasDirectCnImport('export { cn } from "cn";'), true, "catches re-export from cn");
  assert.equal(hasDirectCnImport('import "cn";'), true, "catches side-effect import of cn");
  assert.equal(hasDirectCnImport('import { cn } from "@/lib/cn";'), false, "allows @/lib/cn");
  assert.equal(hasDirectCnImport('// import { createCn } from "cn/engine"\nexport default {};'), false, "ignores comments");

  const allowed = path.join(srcDir, "lib/cn.ts");
  for (const file of listTsFiles(srcDir)) {
    if (file === allowed) continue;
    const body = readFileSync(file, "utf8");
    assert.equal(
      hasDirectCnImport(body),
      false,
      `${path.relative(webDir, file)} must import cn from "@/lib/cn" instead of the "cn" package directly`,
    );
  }
});

test("composer bottom-bar chips keep baseline 11px size, weight, and colors after cn fix", async () => {
  const agentChoices = [
    { key: "claude", label: "Agent A", glyph: cliGlyph("claude"), group: "cli" as const },
    {
      key: "acp:broken",
      label: "Agent B",
      glyph: cliGlyph("codex"),
      group: "acp" as const,
      failing: "not found",
    },
  ];

  // Agent chip (normal)
  await render(<AgentSelect value="claude" choices={agentChoices} onChange={() => undefined} onManage={() => undefined} />);
  const agentNormal = container.querySelector<HTMLElement>('[data-chip="agent"]');
  assert.ok(agentNormal);
  const agentNormalCls = tokens(agentNormal.className);
  assert.ok(agentNormalCls.has("text-2xs"), "agent chip keeps 11px/16px text-2xs");
  assert.ok(agentNormalCls.has("font-normal"), "agent chip keeps explicit 400 weight");
  assert.ok(agentNormalCls.has("text-fg"), "agent chip keeps fg color");
  assert.equal(agentNormalCls.has("text-ui"), false);
  assert.equal(agentNormalCls.has("text-muted"), false);
  assert.equal(agentNormalCls.has("font-medium"), false);

  // Agent chip (failing)
  await render(<AgentSelect value="acp:broken" choices={agentChoices} onChange={() => undefined} onManage={() => undefined} />);
  const agentFailing = container.querySelector<HTMLElement>('[data-chip="agent"][data-signal="failed"]');
  assert.ok(agentFailing);
  const agentFailingCls = tokens(agentFailing.className);
  assert.ok(agentFailingCls.has("text-2xs"), "failing agent chip keeps 11px/16px text-2xs");
  assert.ok(agentFailingCls.has("font-normal"), "failing agent chip keeps explicit 400 weight");
  assert.ok(agentFailingCls.has("text-danger"), "failing agent chip keeps danger color");
  assert.equal(agentFailingCls.has("text-ui"), false);
  assert.equal(agentFailingCls.has("text-fg"), false);

  // Effort chip
  await render(
    <ComposerEffortChip value="high" options={["low", "medium", "high"]} onChange={() => undefined} />,
  );
  const effortTrigger = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(effortTrigger);
  const effortCls = tokens(effortTrigger.className);
  assert.ok(effortCls.has("text-2xs"), "effort chip trigger keeps 11px/16px text-2xs");
  assert.ok(effortCls.has("font-normal"), "effort chip trigger keeps explicit 400 weight");
  assert.ok(effortCls.has("text-fg"), "effort chip trigger keeps fg color");
  assert.equal(effortCls.has("text-ui"), false);
  assert.equal(effortCls.has("text-muted"), false);

  // Model chip + custom model id input
  await render(
    <ComposerModelChip
      source="claude"
      models={[{ id: "model-alpha", label: "Model A", efforts: ["high"], defaultEffort: "high" }]}
      value="model-alpha"
      customId={null}
      onChange={() => undefined}
    />,
  );
  const modelTrigger = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(modelTrigger);
  const modelCls = tokens(modelTrigger.className);
  assert.ok(modelCls.has("text-2xs"), "model chip keeps 11px/16px text-2xs");
  assert.ok(modelCls.has("font-medium"), "model chip keeps 500 weight");
  assert.ok(modelCls.has("text-fg"), "model chip keeps fg color");
  assert.equal(modelCls.has("text-ui"), false);

  // Open model picker and choose Custom... to verify custom model id input
  await act(async () => {
    modelTrigger.click();
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))));
  const customOpt = Array.from(document.querySelectorAll<HTMLElement>('[role="option"]')).find((el) =>
    /custom/i.test(el.textContent ?? ""),
  );
  assert.ok(customOpt, "custom model option renders");
  await act(async () => {
    customOpt.click();
  });
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))));
  const customInput = container.querySelector<HTMLInputElement>("[data-custom-model-input]");
  assert.ok(customInput, "custom model id input opens");
  const customInputCls = tokens(customInput.className);
  assert.ok(customInputCls.has("text-2xs"), "custom model input keeps 11px/16px text-2xs");
  assert.ok(customInputCls.has("font-medium"), "custom model input keeps 500 weight");
  assert.ok(customInputCls.has("text-fg"), "custom model input keeps fg color");
  assert.equal(customInputCls.has("text-ui"), false);

  // Permission chip (normal & narrow)
  await render(
    <ComposerPermissionChip
      source="claude"
      iconOnlyNarrow
      choice={{
        permissionOptions: [
          { value: "auto", label: "Auto" },
          { value: "turbo", label: "Turbo", danger: true },
        ],
        activePermission: "auto",
        setPermission: () => undefined,
      }}
    />,
  );
  const permNormal = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(permNormal);
  const permNormalCls = tokens(permNormal.className);
  assert.ok(permNormalCls.has("text-2xs"), "normal permission chip keeps 11px/16px text-2xs");
  assert.ok(permNormalCls.has("font-normal"), "normal permission chip keeps explicit 400 weight");
  assert.ok(permNormalCls.has("text-fg"), "normal permission chip keeps fg color");
  assert.equal(permNormalCls.has("text-ui"), false);
  assert.equal(permNormalCls.has("text-muted"), false);

  // Permission chip (danger)
  await render(
    <ComposerPermissionChip
      source="claude"
      iconOnlyNarrow
      choice={{
        permissionOptions: [
          { value: "auto", label: "Auto" },
          { value: "turbo", label: "Turbo", danger: true },
        ],
        activePermission: "turbo",
        setPermission: () => undefined,
      }}
    />,
  );
  const permDanger = container.querySelector<HTMLElement>('[role="combobox"][data-signal="danger"]');
  assert.ok(permDanger);
  const permDangerCls = tokens(permDanger.className);
  assert.ok(permDangerCls.has("text-2xs"), "danger permission chip keeps 11px/16px text-2xs");
  assert.ok(permDangerCls.has("font-normal"), "danger permission chip keeps explicit 400 weight");
  assert.ok(permDangerCls.has("text-fg"), "danger permission chip keeps baseline fg text color");
  assert.ok(permDangerCls.has("bg-danger/10"), "danger permission chip keeps danger tint");
  assert.equal(permDangerCls.has("text-ui"), false);
});
