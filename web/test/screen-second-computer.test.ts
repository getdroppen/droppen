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
import {
  acquireMachineLive,
  MACHINE_LIVE_TIMEOUT_MS,
  MachineLiveError,
} from "../src/lib/machines/live.js";
import type { MachineInfo } from "../src/lib/machines/runtime.js";
import { createStore } from "../src/lib/machines/store.js";

function fakeRuntime(initial: Partial<MachineInfo> = {}, onHold?: (info: ReturnType<typeof createStore<MachineInfo>>) => void) {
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
      onHold?.(info);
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

test("MACHINE_LIVE_TIMEOUT_MS matches the 30s multi-relay live connect budget", () => {
  assert.equal(MACHINE_LIVE_TIMEOUT_MS, 30_000);
});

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

test("acquireMachineLive retries via hold when initial state is stale or refused and ignores the prior refusal", async () => {
  for (const kind of ["stale", "refused"] as const) {
    // 1. Fresh retry succeeds after the user fixed the device elsewhere -> resolves and keeps hold.
    {
      const { runtime, info, holds, totalHolds } = fakeRuntime(
        { state: "online", live: kind },
        (store) => {
          store.set({ ...store.get(), retrying: true });
        },
      );
      const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
      assert.equal(totalHolds(), 1, `${kind}: must call hold() to trigger an immediate retry`);
      assert.equal(holds(), 1);
      info.set({ ...info.get(), live: "live", retrying: undefined });
      const release = await waiting;
      assert.equal(holds(), 1);
      release();
      assert.equal(holds(), 0);
    }

    // 2. Fresh retry ends in the same refusal (HubMachine retrying true -> undefined) -> rejects and releases hold.
    {
      const { runtime, info, holds, totalHolds } = fakeRuntime(
        { state: "online", live: kind },
        (store) => {
          store.set({ ...store.get(), retrying: true });
        },
      );
      const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
      assert.equal(totalHolds(), 1);
      // Old refusal is still present while retrying: must not settle until retrying ends.
      let settledEarly = false;
      void waiting.then(
        () => {
          settledEarly = true;
        },
        () => {
          settledEarly = true;
        },
      );
      await Promise.resolve();
      assert.equal(settledEarly, false, `${kind}: prior refusal must not settle before the retry finishes`);
      info.set({ ...info.get(), live: kind, retrying: undefined });
      await assert.rejects(
        waiting,
        (err: unknown) => err instanceof MachineLiveError && err.kind === kind,
      );
      assert.equal(holds(), 0);
    }

    // 3. Fresh retry transitions through live: "connecting" -> refusal -> rejects and releases hold.
    {
      const { runtime, info, holds, totalHolds } = fakeRuntime({ state: "online", live: kind });
      const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
      assert.equal(totalHolds(), 1);
      info.set({ ...info.get(), live: "connecting" });
      info.set({ ...info.get(), live: kind });
      await assert.rejects(
        waiting,
        (err: unknown) => err instanceof MachineLiveError && err.kind === kind,
      );
      assert.equal(holds(), 0);
    }
  }
});

test("acquireMachineLive rejects and releases hold if the machine goes offline, is refused/stale during connect, times out, or aborts", async () => {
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

  // Becomes refused or stale while connecting from copy
  for (const [kind, canManage] of [
    ["refused", false],
    ["refused", true],
    ["stale", true],
  ] as const) {
    const { runtime, info, holds } = fakeRuntime({ state: "online", live: "copy", canManage });
    const waiting = acquireMachineLive(runtime, { timeoutMs: 500 });
    info.set({ ...info.get(), live: kind });
    await assert.rejects(
      waiting,
      (err: unknown) => err instanceof MachineLiveError && err.kind === kind && err.canManage === canManage,
    );
    assert.equal(holds(), 0);
  }

  // Timeout while online records online = true
  {
    const { runtime, holds } = fakeRuntime({ state: "online", live: "copy" });
    await assert.rejects(
      acquireMachineLive(runtime, { timeoutMs: 15 }),
      (err: unknown) => err instanceof MachineLiveError && err.kind === "timeout" && err.online === true,
    );
    assert.equal(holds(), 0);
  }

  // Timeout while state is unknown records online = false
  {
    const { runtime, holds } = fakeRuntime({ state: "unknown", live: "copy" });
    await assert.rejects(
      acquireMachineLive(runtime, { timeoutMs: 15 }),
      (err: unknown) => err instanceof MachineLiveError && err.kind === "timeout" && err.online === false,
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

test("screenActionErrorText formats readable messages with next steps and every key exists in zh-CN, zh-TW, and ja", () => {
  const t = ((key: string, vars?: Record<string, string>) =>
    vars ? key.replace(/\{\{(\w+)\}\}/g, (_, k) => vars[k] ?? "") : key) as Parameters<typeof screenActionErrorText>[2];

  assert.equal(
    screenActionErrorText("create", new MachineLiveError("offline", "Studio Mac", "offline"), t),
    "Studio Mac keeps your screens and cannot be reached right now. Try again once it is online.",
  );
  assert.equal(
    screenActionErrorText("delete", new MachineLiveError("timeout", "Studio Mac", "timeout", false), t),
    "Studio Mac keeps your screens and cannot be reached right now. Try again once it is online.",
  );
  assert.equal(
    screenActionErrorText("create", new MachineLiveError("timeout", "Studio Mac", "timeout", true), t),
    "Studio Mac keeps your screens and is online, but could not be reached right now. Try again.",
  );
  assert.equal(
    screenActionErrorText("update", new MachineLiveError("refused", "Studio Mac", "refused", true, false), t),
    "Studio Mac keeps your screens and does not accept changes from this device. On another of your devices, open my devices and make this device a full device, then try again.",
  );
  assert.equal(
    screenActionErrorText("update", new MachineLiveError("refused", "Studio Mac", "refused", true, true), t),
    "Studio Mac keeps your screens and does not accept changes from this device.",
  );
  assert.equal(
    screenActionErrorText("create", new MachineLiveError("stale", "Studio Mac", "stale"), t),
    "Studio Mac keeps your screens and is waiting for this device to be confirmed. Open Droppen once on another device of the account, then try again.",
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
    "{{name}} keeps your screens and is online, but could not be reached right now. Try again.",
    "{{name}} keeps your screens and does not accept changes from this device.",
    "{{name}} keeps your screens and does not accept changes from this device. On another of your devices, open my devices and make this device a full device, then try again.",
    "{{name}} keeps your screens and is waiting for this device to be confirmed. Open Droppen once on another device of the account, then try again.",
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
