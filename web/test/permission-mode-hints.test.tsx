// Every built-in Claude Code and Codex permission mode carries a localized
// plain-language one-line hint in both the session composer and schedule
// editor, while ACP and Antigravity keep only what the agent reports.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { ComposerPermissionChip, PERMISSION_DEFAULT, PERMISSION_OPTIONS } = await import(
  "../src/features/sessions/composer-controls.js"
);
const { permissionModeHint } = await import("../src/features/sessions/permission-hints.js");
const { classifyPermission } = await import("../src/features/schedule/approval-model.js");

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;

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

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));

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

async function openPermissionRows(): Promise<{
  list: HTMLElement;
  rows: { label: string; hint: string | null; title: string | null; hintClass: string | null }[];
}> {
  const trigger = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(trigger, "permission combobox is rendered");
  await press(trigger);
  const list = [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].find((l) => !l.closest("[hidden]"));
  assert.ok(list, "permission listbox opened");
  const rows = [...list.querySelectorAll<HTMLElement>('[role="option"]')].map((row) => {
    const text = row.textContent ?? "";
    const hintEl = row.querySelector<HTMLElement>("[data-option-hint]");
    const hint = hintEl?.textContent ?? null;
    return {
      label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text,
      hint,
      title: row.getAttribute("title"),
      hintClass: hintEl?.className ?? null,
    };
  });
  return { list, rows };
}

test("every Claude Code and Codex permission option has a non-empty hint in all four languages", async () => {
  for (const cli of ["claude", "codex"] as const) {
    assert.ok(PERMISSION_OPTIONS[cli].length > 0);
    for (const mode of PERMISSION_OPTIONS[cli]) {
      await i18n.changeLanguage("en");
      const en = permissionModeHint(cli, mode, i18n.t);
      assert.ok(typeof en === "string" && en.trim().length > 0, `${cli}/${mode} must have an English hint`);
      for (const lang of LANGS) {
        if (lang === "en") continue;
        await i18n.changeLanguage(lang);
        const localized = permissionModeHint(cli, mode, i18n.t);
        assert.ok(
          typeof localized === "string" && localized.trim().length > 0 && localized !== en,
          `${cli}/${mode} must have a ${lang} translation`,
        );
      }
    }
  }
});

test("dangerous modes and plan carry accurate wording without overclaiming", async () => {
  await i18n.changeLanguage("en");
  const bypass = permissionModeHint("claude", "bypassPermissions", i18n.t) ?? "";
  assert.match(bypass, /never asks/i);
  assert.match(bypass, /skips safety checks/i);

  const fullAccess = permissionModeHint("codex", "full-access", i18n.t) ?? "";
  assert.match(fullAccess, /no sandbox/i);
  assert.match(fullAccess, /never asks/i);

  const planEn = permissionModeHint("claude", "plan", i18n.t) ?? "";
  assert.doesNotMatch(planEn, /approv/i, "plan must not promise an approval step");
  for (const lang of ["zh-CN", "zh-TW", "ja"] as const) {
    await i18n.changeLanguage(lang);
    const planLocalized = permissionModeHint("claude", "plan", i18n.t) ?? "";
    assert.doesNotMatch(planLocalized, /批准|核准|承認/, `plan (${lang}) must not promise an approval step`);
  }
});

test("defaults stay unchanged: Claude defaults to acceptEdits and Codex defaults to auto", () => {
  assert.equal(PERMISSION_DEFAULT.claude, "acceptEdits");
  assert.equal(PERMISSION_DEFAULT.codex, "auto");
});

test("ComposerPermissionChip renders wrapped hints without duplicate titles for Claude Code and Codex in composer and schedule editor", async () => {
  for (const cli of ["claude", "codex"] as const) {
    // Full composer list
    const fullOptions = PERMISSION_OPTIONS[cli].map((p) => ({ value: p, label: p }));
    await render(
      <ComposerPermissionChip
        source={cli}
        choice={{
          permissionOptions: fullOptions,
          activePermission: PERMISSION_DEFAULT[cli],
          setPermission: () => {},
        }}
      />,
    );
    const { list: fullList, rows: fullRows } = await openPermissionRows();
    assert.match(fullList.className, /26rem/, `${cli} list allows 26rem width for hints`);
    assert.match(fullList.className, /28rem/, `${cli} list raises max-height so the last option fits`);
    assert.match(fullList.className, /\brelative\b/, `${cli} popup establishes positioning context`);
    assert.match(fullList.className, /\bscroll-py-7\b/, `${cli} popup reserves scroll padding for scroll arrows`);
    assert.equal(fullRows.length, fullOptions.length);
    for (const row of fullRows) {
      assert.ok(row.hint && row.hint.trim().length > 0, `${cli} composer option ${row.label} must show a hint`);
      assert.equal(row.title, null, `${cli} option ${row.label} omits duplicate title when inline hint is shown`);
      assert.match(row.hintClass ?? "", /\bblock\b/, `${cli} hint wraps onto its own line`);
    }

    // Schedule editor list (filters out Claude's interactive `default` mode)
    const scheduleOptions = PERMISSION_OPTIONS[cli]
      .filter((mode) => classifyPermission(cli, mode, false) !== "unknown")
      .map((mode) => ({ value: mode, label: mode }));
    if (cli === "claude") {
      assert.ok(!scheduleOptions.some((o) => o.value === "default"), "schedule editor omits Claude default");
    }
    await render(
      <ComposerPermissionChip
        source={cli}
        choice={{
          permissionOptions: scheduleOptions,
          activePermission: "auto",
          setPermission: () => {},
        }}
      />,
    );
    const { rows: scheduleRows } = await openPermissionRows();
    assert.equal(scheduleRows.length, scheduleOptions.length);
    for (const row of scheduleRows) {
      assert.ok(row.hint && row.hint.trim().length > 0, `${cli} schedule option ${row.label} must show a hint`);
    }
  }
});

test("ACP, Antigravity, and Turbo stay on the standard 20rem single-line list and never add static CLI hints", async () => {
  assert.equal(permissionModeHint("acp", "auto", i18n.t), undefined);
  assert.equal(permissionModeHint("agy", "auto", i18n.t), undefined);

  for (const source of ["acp", "agy"] as const) {
    await render(
      <ComposerPermissionChip
        source={source}
        choice={{
          permissionOptions: [
            { value: "default", label: "Default", hint: "Agent's own description", about: "Agent's own description" },
            { value: "auto", label: "Auto" },
            { value: "turbo", label: "Turbo" },
          ],
          activePermission: "default",
          setPermission: () => {},
        }}
      />,
    );
    const { list, rows } = await openPermissionRows();
    assert.doesNotMatch(list.className, /26rem/, `${source} stays on standard 20rem list width`);
    assert.doesNotMatch(list.className, /28rem/, `${source} stays on standard 20rem list height`);
    assert.deepEqual(
      rows.map(({ label, hint }) => ({ label, hint })),
      [
        { label: "Default", hint: "Agent's own description" },
        { label: "Auto", hint: null },
        { label: "Turbo", hint: "restarts agent, skips all prompts" },
      ],
    );
    assert.doesNotMatch(rows[0].hintClass ?? "", /\bblock\b/, `${source} agent description stays single-line`);
    assert.equal(rows[0].title, "Agent's own description", `${source} keeps hover title for single-line truncated hint`);
    assert.doesNotMatch(rows[2].hintClass ?? "", /\bblock\b/, `${source} Turbo hint stays single-line`);
  }
});
