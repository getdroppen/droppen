// Scheduled task permission picker: Claude excludes `default` because the
// server's unattended-task validator rejects interactive-only `default`, while
// keeping the leading "CLI default" (`""`) entry and the five non-default modes.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true });
const { act } = await import("react");
const { PERMISSION_OPTIONS } = await import("../src/features/sessions/composer-controls.js");
const { LegacyScheduleSection, schedulePermissionOptions } = await import("../src/features/settings/legacy-schedule-section.js");

type Transport = import("../src/lib/transport/index.js").Transport;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function press(el: Element) {
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    await sleep(20);
  });
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    await sleep(20);
  });
}

test("schedulePermissionOptions omits Claude default while preserving the five schedulable modes and Codex", () => {
  assert.ok(PERMISSION_OPTIONS.claude.includes("default"), "composer offers default for Claude");
  assert.deepEqual(schedulePermissionOptions("claude"), [
    "acceptEdits",
    "auto",
    "plan",
    "dontAsk",
    "bypassPermissions",
  ]);
  assert.equal(schedulePermissionOptions("claude").includes("default"), false);
  assert.deepEqual(schedulePermissionOptions("codex"), PERMISSION_OPTIONS.codex);
});

test("the schedule form's Claude permission dropdown keeps CLI default and omits default", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/scheduled-tasks") return Response.json({ tasks: [] });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/dev/work"] });
      if (url.pathname === "/api/models") {
        return Response.json({
          models: [{ id: "model-alpha", label: "Model A", efforts: ["low", "high"], defaultEffort: "high" }],
          source: "cache",
        });
      }
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [],
          defaultAccountId: null,
          defaultCodexAccountId: null,
          local: {
            claude: { state: "signed_in", rest: [], isDefault: true },
            codex: { state: "signed_in", rest: [], isDefault: true },
          },
        });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ accountId: null, reason: "local", model: null, placed: false });
      }
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const page = await harness.mountTree(<LegacyScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("add scheduled task button", () =>
    [...document.querySelectorAll("button")].some((b) => /add scheduled task/i.test(b.textContent ?? "")),
  );
  const addBtn = [...document.querySelectorAll("button")].find((b) => /add scheduled task/i.test(b.textContent ?? ""))!;
  await press(addBtn);

  // Locate the permission SelectField combobox inside the "permission" SettingField.
  await until("permission field combobox", () => {
    const labels = [...document.querySelectorAll("span")].filter((s) => s.textContent?.trim() === "permission");
    return labels.some((l) => l.parentElement?.querySelector('[role="combobox"]') !== null);
  });
  const permLabel = [...document.querySelectorAll("span")].find(
    (s) => s.textContent?.trim() === "permission" && s.parentElement?.querySelector('[role="combobox"]') !== null,
  )!;
  const combobox = permLabel.parentElement!.querySelector<HTMLElement>('[role="combobox"]')!;
  assert.equal(combobox.textContent?.trim(), "CLI default");

  await press(combobox);
  await until("permission options rendered", () => document.querySelectorAll('[role="option"]').length > 0);
  const labels = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => o.textContent?.trim() ?? "");
  assert.deepEqual(labels, ["CLI default", "acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"]);
  assert.equal(labels.includes("default"), false, "scheduled task dropdown must not offer Claude default");
});
