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
import { build as buildCnTables } from "cn/build";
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

test("web/src imports cn exclusively through @/lib/cn", () => {
  const allowed = path.join(srcDir, "lib/cn.ts");
  const directImportRe =
    /^\s*(?:import|export)\b[^;\n]*\bfrom\s+["']cn(?:\/[^"']*)?["']|^\s*import\s+["']cn(?:\/[^"']*)?["']/m;
  for (const file of listTsFiles(srcDir)) {
    if (file === allowed) continue;
    const body = readFileSync(file, "utf8");
    assert.doesNotMatch(
      body,
      directImportRe,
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
  assert.ok(permDangerCls.has("text-fg"), "danger permission chip keeps baseline fg text color");
  assert.ok(permDangerCls.has("bg-danger/10"), "danger permission chip keeps danger tint");
  assert.equal(permDangerCls.has("text-ui"), false);
});
