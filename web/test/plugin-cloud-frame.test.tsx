// Cloud plugin chunk load failure recovery (`plugins/registry.tsx` +
// `plugins/lazy-cloud-frame.tsx`): dynamic import failures surface cleanly as
// errors instead of hanging in `loading`, and `LazyCloudPluginFrame` retries
// without needing a full page reload.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom, until } from "./live-dom.js";

const container = installLiveDom({ act: true });

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { createRoot } = await import("react-dom/client");
const { activateCloudPluginSafe } = await import("../src/plugins/registry.js");
const { LazyCloudPluginFrame } = await import("../src/plugins/lazy-cloud-frame.js");
type PluginStatus = import("../src/plugins/types.js").PluginStatus;

const SAMPLE_STATUS: PluginStatus = {
  id: "demo-plugin",
  version: "0.1.0",
  name: { en: "Demo" },
  enabled: true,
  switchedOn: true,
  compatible: true,
  forced: false,
  reason: null,
  notice: null,
  notices: [],
  build: "0.1.0-aaaa",
  entry: "/plugins/demo/index.js",
  aliases: [],
  permissions: [],
  cloud: true,
};

test("activateCloudPluginSafe catches chunk load rejection and returns { ok: false, error }", async () => {
  const result = await activateCloudPluginSafe("m-1", SAMPLE_STATUS, async () => {
    throw new Error("Failed to fetch dynamically imported module: cloud-frame");
  });
  assert.equal(result.ok, false);
  if (!result.ok) {
    assert.match(result.error, /Failed to fetch dynamically imported module/);
  }
});

test("LazyCloudPluginFrame catches a chunk load failure and recovers on retry without page reload", async (t) => {
  t.mock.method(console, "error", () => undefined);
  let calls = 0;
  const flakyLoad = async () => {
    calls += 1;
    if (calls === 1) throw new Error("transient network error");
    return {
      default: function MockFrame() {
        return <div data-cloud-frame-ok="">loaded on attempt {calls}</div>;
      },
    };
  };

  const root = createRoot(container as never);
  t.after(() => React.act(() => root.unmount()));

  await React.act(async () => {
    root.render(
      <LazyCloudPluginFrame
        load={flakyLoad as never}
        machine="m-1"
        status={SAMPLE_STATUS}
        mode="route"
        route={{ subpath: "", search: "" }}
      />,
    );
  });

  await until("retry button rendered", () => (container.textContent ?? "").includes("failed to load plugin"));
  const retryBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "retry");
  assert.ok(retryBtn, "retry button is offered");

  await React.act(async () => {
    retryBtn.click();
  });

  await until("frame loaded after retry", () => (container.textContent ?? "").includes("loaded on attempt 2"));
  assert.equal(calls, 2);
});
