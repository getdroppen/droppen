import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../src/api/errors.js";
import { screenActionErrorText } from "../src/app/screens.js";
import { ja } from "../src/i18n/ja.js";
import { onboardingJa } from "../src/i18n/onboarding.ja.js";
import { onboardingZhCN } from "../src/i18n/onboarding.zh-CN.js";
import { onboardingZhTW } from "../src/i18n/onboarding.zh-TW.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { acquireMachineLive, MachineLiveError } from "../src/lib/machines/live.js";
import type { MachineInfo } from "../src/lib/machines/runtime.js";
import { createStore } from "../src/lib/machines/store.js";

function fakeRuntime(initial: Partial<MachineInfo> = {}) {
  const info = createStore<MachineInfo>({
    key: "m-studio-mac",
    name: "Studio Mac",
    state: "online",
    since: 0,
    canManage: true,
    live: "copy",
    ...initial,
  });
  let holds = 0;
  let totalHolds = 0;
  const runtime = {
    info: () => info,
    hold: () => {
      holds += 1;
      totalHolds += 1;
      let released = false;
      return () => {
        if (released) return;
        released = true;
        holds -= 1;
      };
    },
  };
  return { runtime, info, holds: () => holds, totalHolds: () => totalHolds };
}

test("acquireMachineLive resolves immediately when already live and holds until released", async () => {
  const { runtime, holds, totalHolds } = fakeRuntime({ live: "live" });
  const release = await acquireMachineLive(runtime, { timeoutMs: 100 });
  assert.equal(totalHolds(), 1);
  assert.equal(holds(), 1);
  release();
  assert.equal(holds(), 0);
});

test("acquireMachineLive holds a disconnected online main machine and resolves once it comes live", async () => {
  const { runtime, info, holds } = fakeRuntime({ state: "online", live: "copy" });
  const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
  assert.equal(holds(), 1, "must hold the main machine to trigger dialing");
  info.set({ ...info.get(), live: "connecting" });
  info.set({ ...info.get(), live: "live" });
  const release = await waiting;
  assert.equal(holds(), 1, "caller keeps the hold until its request finishes");
  release();
  assert.equal(holds(), 0);
});

test("acquireMachineLive rejects immediately when the main machine is offline without holding it", async () => {
  const { runtime, totalHolds } = fakeRuntime({ state: "offline", live: "copy" });
  await assert.rejects(
    acquireMachineLive(runtime, { timeoutMs: 500 }),
    (err: unknown) =>
      err instanceof MachineLiveError && err.kind === "offline" && err.machineName === "Studio Mac",
  );
  assert.equal(totalHolds(), 0);
});

test("acquireMachineLive rejects and releases hold if the machine goes offline, is refused/stale, times out, or aborts", async () => {
  // Goes offline mid-connect
  {
    const { runtime, info, holds } = fakeRuntime({ state: "online", live: "copy" });
    const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
    info.set({ ...info.get(), state: "offline", live: "copy" });
    await assert.rejects(
      waiting,
      (err: unknown) => err instanceof MachineLiveError && err.kind === "offline",
    );
    assert.equal(holds(), 0);
  }

  // Refused / stale
  for (const kind of ["refused", "stale"] as const) {
    const { runtime, holds } = fakeRuntime({ state: "online", live: kind });
    await assert.rejects(
      acquireMachineLive(runtime, { timeoutMs: 500 }),
      (err: unknown) => err instanceof MachineLiveError && err.kind === kind,
    );
    assert.equal(holds(), 0);
  }

  // Timeout
  {
    const { runtime, holds } = fakeRuntime({ state: "online", live: "copy" });
    await assert.rejects(
      acquireMachineLive(runtime, { timeoutMs: 15 }),
      (err: unknown) => err instanceof MachineLiveError && err.kind === "timeout",
    );
    assert.equal(holds(), 0);
  }

  // Abort
  {
    const { runtime, holds } = fakeRuntime({ state: "online", live: "copy" });
    const controller = new AbortController();
    const waiting = acquireMachineLive(runtime, { timeoutMs: 500, signal: controller.signal });
    controller.abort();
    await assert.rejects(
      waiting,
      (err: unknown) => err instanceof DOMException && err.name === "AbortError",
    );
    assert.equal(holds(), 0);
  }
});

test("screenActionErrorText formats readable messages and every key exists in zh-CN, zh-TW, and ja", () => {
  const t = ((key: string, vars?: Record<string, string>) =>
    vars ? key.replace(/\{\{(\w+)\}\}/g, (_, k) => vars[k] ?? "") : key) as Parameters<typeof screenActionErrorText>[2];

  assert.equal(
    screenActionErrorText("create", new MachineLiveError("offline", "Studio Mac", "offline"), t),
    "Studio Mac keeps your screens and cannot be reached right now. Try again once it is online.",
  );
  assert.equal(
    screenActionErrorText("delete", new MachineLiveError("timeout", "Studio Mac", "timeout"), t),
    "Studio Mac keeps your screens and cannot be reached right now. Try again once it is online.",
  );
  assert.equal(
    screenActionErrorText("update", new MachineLiveError("refused", "Studio Mac", "refused"), t),
    "Studio Mac keeps your screens and does not accept changes from this device.",
  );
  assert.equal(
    screenActionErrorText("create", new MachineLiveError("stale", "Studio Mac", "stale"), t),
    "Studio Mac keeps your screens and is waiting for this device to be confirmed.",
  );
  assert.equal(
    screenActionErrorText("create", new ApiError({ error: "boom", hint: "disk full" }), t),
    "The screen could not be made: disk full",
  );
  assert.equal(
    screenActionErrorText("delete", new ApiError({ error: "boom", hint: "locked" }), t),
    "The screen could not be deleted: locked",
  );
  assert.equal(
    screenActionErrorText("update", new ApiError({ error: "boom", hint: "too long" }), t),
    "The screen could not be updated: too long",
  );

  const requiredKeys = [
    "{{name}} keeps your screens and cannot be reached right now. Try again once it is online.",
    "{{name}} keeps your screens and does not accept changes from this device.",
    "{{name}} keeps your screens and is waiting for this device to be confirmed.",
    "The screen could not be made: {{message}}",
    "The screen could not be deleted: {{message}}",
    "The screen could not be updated: {{message}}",
  ];
  const merged = {
    "zh-CN": { ...zhCN, ...onboardingZhCN },
    "zh-TW": { ...zhTW, ...onboardingZhTW },
    ja: { ...ja, ...onboardingJa },
  };
  for (const [lang, table] of Object.entries(merged)) {
    for (const key of requiredKeys) {
      assert.ok(table[key], `missing ${lang} translation for ${key}`);
    }
  }
});
