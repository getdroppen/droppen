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

async function openPermissionRows(): Promise<{ label: string; hint: string | null }[]> {
  const trigger = container.querySelector<HTMLElement>('[role="combobox"]');
  assert.ok(trigger, "permission combobox is rendered");
  await press(trigger);
  const list = [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].find((l) => !l.closest("[hidden]"));
  assert.ok(list, "permission listbox opened");
  return [...list.querySelectorAll<HTMLElement>('[role="option"]')].map((row) => {
    const text = row.textContent ?? "";
    const hint = row.querySelector("[data-option-hint]")?.textContent ?? null;
    return { label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text, hint };
  });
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

test("defaults stay unchanged: Claude defaults to acceptEdits and Codex defaults to auto", () => {
  assert.equal(PERMISSION_DEFAULT.claude, "acceptEdits");
  assert.equal(PERMISSION_DEFAULT.codex, "auto");
});

test("ComposerPermissionChip renders a hint for every Claude Code and Codex option in both composer and schedule editor", async () => {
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
    const fullRows = await openPermissionRows();
    assert.equal(fullRows.length, fullOptions.length);
    for (const row of fullRows) {
      assert.ok(row.hint && row.hint.trim().length > 0, `${cli} composer option ${row.label} must show a hint`);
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
    const scheduleRows = await openPermissionRows();
    assert.equal(scheduleRows.length, scheduleOptions.length);
    for (const row of scheduleRows) {
      assert.ok(row.hint && row.hint.trim().length > 0, `${cli} schedule option ${row.label} must show a hint`);
    }
  }
});

test("ACP and Antigravity sessions show agent-reported descriptions only and never add static CLI hints", async () => {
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
          ],
          activePermission: "default",
          setPermission: () => {},
        }}
      />,
    );
    const rows = await openPermissionRows();
    assert.deepEqual(rows, [
      { label: "Default", hint: "Agent's own description" },
      { label: "Auto", hint: null },
    ]);
  }
});
