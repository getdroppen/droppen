// An effort rung and a permission mode read the same in every language: the
// identifier the CLI takes (`low`, `xhigh`, `plan`, `bypassPermissions`,
// `full-access`), on the closed chip and in every row of the open list. The
// owner's call after #724, which had named them in Chinese and Japanese:
// 「权限和模型的推理等级应该是不需要i18n 的，先恢复纯英文吧」.
//
// An ACP agent's modes keep the labels the agent published, untranslated too;
// Turbo is "Turbo", and only what it does is said in the page's words. A bypass
// and Turbo keep their danger colour.
//
// Driven in a real DOM with every language's tables loaded, under en, zh-CN,
// zh-TW and ja; then once more under a zh-CN that translates the identifiers
// and the words #724 used, which must change nothing on screen.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import type { i18n as I18n } from "i18next";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { default: langZhCN } = await import("../src/i18n/lang-zh-CN.js");
const { ComposerChoiceChips, EFFORT_FALLBACK, PERMISSION_OPTIONS } = await import("../src/features/sessions/composer-controls.js");

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  await i18n.changeLanguage("en");
});

async function render(node: React.ReactNode, using: I18n = i18n): Promise<void> {
  await act(async () => root?.unmount());
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={using}>{node}</I18nextProvider>));
}

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));

/** A mouse press and release on `el`, as a browser sends them. */
async function press(el: HTMLElement): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
  await act(async () => {
    el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
}

/** The chip a picker is drawn as, found by its name in the page's language. */
function chip(name: string): HTMLElement {
  const found = container.querySelector<HTMLElement>(`[role="combobox"][aria-label="${name}"]`);
  assert.ok(found, `a "${name}" picker is on the page`);
  return found;
}

/** The merged model + effort trigger chip. */
function modelEffortChip(): HTMLElement {
  const found = container.querySelector<HTMLElement>('[data-chip="model-effort"]');
  assert.ok(found, "the merged model+effort picker is on the page");
  return found;
}

/** The effort label shown on the closed merged model+effort chip. */
function effortValue(): string {
  const el = modelEffortChip().querySelector<HTMLElement>("[data-effort-value]");
  assert.ok(el, "the effort label is shown on the closed chip");
  return el.textContent ?? "";
}

/** Each effort option inside the open merged model+effort popover, located by its localized group name. */
async function effortRows(using: I18n = i18n): Promise<{ label: string; hint: string | null }[]> {
  await press(modelEffortChip());
  const effortName = using.t("effort");
  const group = [
    ...document.querySelectorAll<HTMLElement>(`[data-composer-model-popover] [role="radiogroup"][aria-label="${effortName}"]`),
  ].find((g) => !g.closest("[hidden]"));
  assert.ok(group, `the "${effortName}" effort group is open`);
  return [...group.querySelectorAll<HTMLElement>('[role="radio"]')].map((row) => {
    const text = row.textContent ?? "";
    const hint = row.querySelector("[data-option-hint]")?.textContent ?? null;
    return { label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text, hint };
  });
}

/** Each row of the list `trigger` opens: its name, apart from what it says after it. */
async function rows(trigger: HTMLElement): Promise<{ label: string; hint: string | null }[]> {
  await press(trigger);
  const list = [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].find((l) => !l.closest("[hidden]"));
  assert.ok(list, "the list is open");
  return [...list.querySelectorAll<HTMLElement>('[role="option"]')].map((row) => {
    const text = row.textContent ?? "";
    const hint = row.querySelector("[data-option-hint]")?.textContent ?? null;
    return { label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text, hint };
  });
}

type Model = { id: string; label: string | null; efforts: string[] | null; defaultEffort: string | null };

/** What `useComposerChoice` hands the chips for a CLI session: the model's rungs and the CLI's own modes, each its own label. */
function cliChoice(cli: "claude" | "codex", efforts: string[], effort: string, permission: string) {
  const model: Model = { id: `${cli}-model`, label: null, efforts, defaultEffort: effort };
  return {
    models: [model],
    activeModel: model,
    customModel: null,
    effortOptions: efforts,
    activeEffort: effort,
    modelsAreFallback: false,
    modelsHidden: 0,
    pickModel: () => {},
    setEffort: () => {},
    permissionOptions: PERMISSION_OPTIONS[cli].map((p) => ({ value: p, label: p })),
    activePermission: permission,
    setPermission: () => {},
  };
}

/** An Antigravity session's, as the device lists it: the agent's own modes, then Droppen's Turbo. */
function agyChoice(permission: string) {
  const model: Model = { id: "gemini-4-neon", label: "Gemini 4 Neon", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" };
  return {
    models: [model],
    activeModel: model,
    customModel: null,
    effortOptions: ["low", "medium", "high", "xhigh"],
    activeEffort: "xhigh",
    modelsAreFallback: false,
    modelsHidden: 0,
    pickModel: () => {},
    setEffort: () => {},
    permissionOptions: [
      { value: "default", label: "Default" },
      { value: "accept-edits", label: "Accept edits" },
      { value: "auto", label: "Auto" },
      { value: "plan", label: "Plan" },
      { value: "turbo", label: "turbo", hint: "the agent's words", about: "the agent's words", danger: true },
    ],
    activePermission: permission,
    setPermission: () => {},
  };
}

// Claude's rungs as a model with every one publishes them, `ultra` included.
const CLAUDE_EFFORTS = [...EFFORT_FALLBACK.claude, "ultra"];

test("the effort picker says each rung's identifier in every language", async () => {
  for (const lang of LANGS) {
    await i18n.changeLanguage(lang);
    for (const [cli, efforts] of [["claude", CLAUDE_EFFORTS], ["codex", EFFORT_FALLBACK.codex]] as const) {
      for (const effort of efforts) {
        await render(<ComposerChoiceChips source={cli} choice={cliChoice(cli, [...efforts], effort, "auto")} />);
        assert.equal(effortValue(), effort, `${lang} ${cli}: the closed chip says ${effort}`);
      }
      await render(<ComposerChoiceChips source={cli} choice={cliChoice(cli, [...efforts], "low", "auto")} />);
      assert.deepEqual(await effortRows(), efforts.map((label) => ({ label, hint: null })), `${lang} ${cli}: the open list`);
    }
  }
});

test("the permission picker says each CLI mode's identifier in every language, a bypass in the danger colour", async () => {
  const danger = new Set(["bypassPermissions", "full-access", "bypass-all"]);
  for (const lang of LANGS) {
    await i18n.changeLanguage(lang);
    for (const cli of ["claude", "codex"] as const) {
      for (const mode of PERMISSION_OPTIONS[cli]) {
        await render(<ComposerChoiceChips source={cli} choice={cliChoice(cli, ["low", "medium"], "low", mode)} />);
        const closed = chip(i18n.t("permission"));
        assert.equal(closed.textContent, mode, `${lang} ${cli}: the closed chip says ${mode}`);
        assert.equal(closed.getAttribute("data-signal"), danger.has(mode) ? "danger" : null, `${lang} ${cli} ${mode}: the danger colour`);
      }
      await render(<ComposerChoiceChips source={cli} choice={cliChoice(cli, ["low", "medium"], "low", PERMISSION_OPTIONS[cli][0]!)} />);
      assert.deepEqual(
        await rows(chip(i18n.t("permission"))),
        PERMISSION_OPTIONS[cli].map((label) => ({ label, hint: null })),
        `${lang} ${cli}: the open list`,
      );
    }
  }
});

test("an ACP agent's modes keep its own labels and Turbo is “Turbo” in every language; only what Turbo does is translated", async () => {
  for (const lang of LANGS) {
    await i18n.changeLanguage(lang);
    const does = i18n.t("restarts agent, skips all prompts");
    if (lang !== "en") assert.notEqual(does, "restarts agent, skips all prompts", `${lang} says what Turbo does in its own words`);
    await render(<ComposerChoiceChips source="acp" choice={agyChoice("default")} />);
    assert.equal(effortValue(), "xhigh", `${lang}: the agent's rung, as it is`);
    assert.deepEqual(await effortRows(), ["low", "medium", "high", "xhigh"].map((label) => ({ label, hint: null })), `${lang}: the agent's rungs`);
    await render(<ComposerChoiceChips source="acp" choice={agyChoice("default")} />);
    assert.deepEqual(
      await rows(chip(i18n.t("permission"))),
      [
        { label: "Default", hint: null },
        { label: "Accept edits", hint: null },
        { label: "Auto", hint: null },
        { label: "Plan", hint: null },
        { label: "Turbo", hint: does },
      ],
      `${lang}: the agent's modes, then Turbo`,
    );
    await render(<ComposerChoiceChips source="acp" choice={agyChoice("turbo")} />);
    const turbo = chip(i18n.t("permission"));
    assert.equal(turbo.textContent, "Turbo", `${lang}: the closed chip in Turbo`);
    assert.equal(turbo.getAttribute("data-signal"), "danger", `${lang}: Turbo in the danger colour`);
  }
});

test("a table that translates the identifiers, or the words #724 named them with, changes nothing on screen", async () => {
  // As if the tables had them again: the rungs and modes by their own names and by #724's English keys.
  const poisoned = makeI18n({
    lng: "zh-CN",
    resources: {
      "zh-CN": {
        translation: {
          ...langZhCN,
          low: "低", high: "高", xhigh: "极高", ultra: "超", plan: "计划", acceptEdits: "允许改文件", bypassPermissions: "跳过全部确认", "full-access": "完全访问", Turbo: "涡轮", Plan: "计划", Default: "默认",
          "Low effort": "低推理", "High effort": "高推理", "Extra high": "极高推理", "Plan only": "仅制定计划", "Accept edits": "允许改文件", "Bypass all": "跳过全部确认", "Full access": "完全访问",
        },
      },
    },
  });
  await render(<ComposerChoiceChips source="claude" choice={cliChoice("claude", CLAUDE_EFFORTS, "xhigh", "bypassPermissions")} />, poisoned);
  assert.equal(effortValue(), "xhigh");
  assert.equal(chip(poisoned.t("permission")).textContent, "bypassPermissions");
  await render(<ComposerChoiceChips source="claude" choice={cliChoice("claude", CLAUDE_EFFORTS, "low", "plan")} />, poisoned);
  assert.deepEqual((await effortRows(poisoned)).map((r) => r.label), CLAUDE_EFFORTS);
  await render(<ComposerChoiceChips source="claude" choice={cliChoice("claude", CLAUDE_EFFORTS, "low", "plan")} />, poisoned);
  assert.deepEqual((await rows(chip(poisoned.t("permission")))).map((r) => r.label), PERMISSION_OPTIONS.claude);
  await render(<ComposerChoiceChips source="codex" choice={cliChoice("codex", EFFORT_FALLBACK.codex, "high", "full-access")} />, poisoned);
  assert.equal(chip(poisoned.t("permission")).textContent, "full-access");
  await render(<ComposerChoiceChips source="acp" choice={agyChoice("default")} />, poisoned);
  assert.deepEqual((await rows(chip(poisoned.t("permission")))).map((r) => r.label), ["Default", "Accept edits", "Auto", "Plan", "Turbo"]);
});
