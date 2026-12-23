// The scheduled tasks page of a device from before run records: renaming and
// switching a task there, and what a refusal leaves behind.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { createClock } from "../fixtures/datasets/common.js";
import { createMockServer } from "../fixtures/mock-transport.js";
import { getScenario } from "../fixtures/scenarios/index.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true, resizeObserver: true });
const { act } = await import("react");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");

type Transport = import("../src/lib/transport/index.js").Transport;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const row = (id: string) => document.querySelector<HTMLElement>(`[data-scheduled-task="${id}"]`);
const press = (el: HTMLElement | null | undefined) =>
  act(async () => {
    assert.ok(el, "nothing to press");
    el.click();
    await sleep(20);
  });

test("on a device from before run records a task is renamed and switched, and a refusal changes nothing", async (t) => {
  const server = createMockServer(getScenario("settings-schedules-old-device").createState(createClock()), { replyDelayMs: 0 });
  const { state } = server;
  const sent: unknown[] = [];
  let refuse = false;
  harness.openLocalMachine({
    ...server.transport,
    fetch: async (request: Request) => {
      if (request.method === "PATCH") {
        sent.push(await request.clone().json());
        if (refuse) return Response.json({ error: "that task is gone" }, { status: 409 });
      }
      return server.transport.fetch(request);
    },
    openSocket: harness.noopSocket,
  } as Transport);
  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => {
    page.unmount();
    server.dispose();
  });
  await until("the old list", () => row("sched-daily-digest") !== null);
  const stored = () => state.schedules.schedules.find((s) => s.id === "sched-daily-digest")!;
  const button = (label: RegExp) =>
    [...row("sched-daily-digest")!.querySelectorAll("button")].find((b) => label.test(b.getAttribute("aria-label") ?? b.textContent ?? ""));
  const name = stored().name;

  await press([...row("sched-daily-digest")!.querySelectorAll("button")].find((b) => b.textContent?.includes(name)));
  const input = row("sched-daily-digest")!.querySelector("input")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!.call(input, "Morning digest");
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
    input.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await sleep(40);
  });
  await until("the new name", () => /Morning digest/.test(row("sched-daily-digest")?.textContent ?? ""));
  assert.equal(stored().name, "Morning digest");

  await press(button(/pause|disable/i));
  await until("paused", () => stored().state === "paused");
  assert.deepEqual(sent, [{ name: "Morning digest" }, { enabled: false }]);

  refuse = true;
  await press(button(/enable|resume/i));
  await until("asked", () => sent.length === 3);
  assert.equal(stored().state, "paused");
  assert.deepEqual(page.errors, []);
});
