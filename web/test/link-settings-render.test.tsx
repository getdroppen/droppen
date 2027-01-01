// The local settings' "Droppen" section for a computer that is still in the
// account but no longer runs AI there (`GET /api/cloud` `state: "not_hosting"`,
// chain v3 `SetHost false`): it reads as linked — not signed out — says it runs
// no AI, and keeps the controls to disconnect it.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { I18nextProvider } from "react-i18next";
import { AggregatorLine, cloudKey, DroppenSection, RotationNote } from "../src/features/link/link-settings.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { makeI18n } from "./render.js";

const i18n = makeI18n({
  lng: "en",
  resources: { en: { translation: {} } }
});

function status(
  state: string,
  overrides: {
    devices?: number;
    connected?: boolean;
    hubWeb?: string;
    link?: Record<string, unknown>;
  } = {},
) {
  return {
    state,
    localAuth: true,
    canManage: true,
    hub: "wss://hub.example",
    hubWeb: overrides.hubWeb ?? "https://hub.example",
    owner: "me",
    remoteAccess: [],
    aggregator: { enabled: false },
    account: { id: "a-1", email: "me@example.com", fingerprint: "aa bb" },
    machine: { hostname: "laptop", id: "m-1", fingerprint: "cc dd" },
    link: {
      running: true,
      connected: overrides.connected ?? false,
      sinceMs: null,
      error: null,
      refused: null,
      alarms: [],
      machines: 1,
      devices: overrides.devices ?? 2,
      ...overrides.link,
    },
  };
}

function draw(
  state: string,
  overrides?: {
    devices?: number;
    connected?: boolean;
    hubWeb?: string;
    link?: Record<string, unknown>;
  },
): string {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, retryOnMount: false, gcTime: Infinity } } });
  client.setQueryData(cloudKey(LOCAL), status(state, overrides));
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={client}>
        <DroppenSection />
      </QueryClientProvider>
    </I18nextProvider>,
  );
  client.clear();
  return html;
}

test("a computer that stopped running AI reads as linked, says so, and can still be disconnected", () => {
  const html = draw("not_hosting", { devices: 1 });
  assert.match(html, /data-testid="droppen-linked"/);
  assert.match(html, /in the account · not running AI in it/);
  assert.match(html, /data-testid="droppen-unlink"/);
  assert.doesNotMatch(html, /droppen-removed/);
  assert.doesNotMatch(html, /droppen-next-step/, "not_hosting does not show the phone next-step hint");
});

test("a linked computer shows the single-line phone hint only when the account has at most one browser or phone", () => {
  const oneDevice = draw("linked", { devices: 1, connected: true, hubWeb: "https://my.selfhosted.test" });
  assert.match(oneDevice, /data-testid="droppen-linked"/);
  assert.match(oneDevice, /data-testid="droppen-next-step"/);
  assert.match(oneDevice, /href="https:\/\/my\.selfhosted\.test"[^>]*data-testid="droppen-next-step-link"[^>]*>my\.selfhosted\.test<\/a>/);
  // The host appears once as the inline link (not duplicated on a second line).
  assert.equal((oneDevice.match(/my\.selfhosted\.test/g) ?? []).length, 2, "href attribute + single visible link text");
  assert.doesNotMatch(oneDevice, /not running AI in it/);
  assert.match(oneDevice, /data-testid="droppen-unlink"/);

  const twoDevices = draw("linked", { devices: 2, connected: true, hubWeb: "https://my.selfhosted.test" });
  assert.match(twoDevices, /data-testid="droppen-linked"/);
  assert.doesNotMatch(twoDevices, /droppen-next-step/, "hidden once another browser or phone is paired");
});

// S1-4: the aggregator's line — this computer controlling the other devices
// with its one identity, and the content keys it holds of those that accept it.
function line(aggregator: Record<string, unknown>, canManage = true): string {
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <AggregatorLine aggregator={aggregator as never} canManage={canManage} busy={false} onSet={() => undefined} />
    </I18nextProvider>,
  );
}

test("the aggregator says how many devices that accept its control it holds the content keys of, what is missing and what is too old", () => {
  const on = (hosts: unknown[], extra: Record<string, unknown> = {}) => line({ enabled: true, state: "on", signedIn: true, hosts, ...extra });
  assert.match(on([]), /no device accepts control from this one yet/);
  const all = on([
    { id: "m-2", latestEpoch: 3, epochs: [0, 1, 2, 3], policy: true },
    { id: "m-3", latestEpoch: 0, epochs: [0], policy: true },
  ]);
  assert.match(all, /content keys of 2 of 2 devices that accept its control/);
  assert.doesNotMatch(all, /missing/);
  const gap = on(
    [
      { id: "m-2", latestEpoch: 4, epochs: [0, 1, 2, 3], policy: true },
      { id: "m-3", latestEpoch: 0, epochs: [0], policy: false },
    ],
    { askedMs: Date.UTC(2026, 9, 18, 12, 0) },
  );
  assert.match(gap, /content keys of 1 of 2/);
  assert.match(gap, /missing: m-2 · asked the account(&#x27;|')s full devices at/);
  assert.match(gap, /update Droppen on m-3/);
  assert.match(gap, /data-testid="droppen-aggregate"[^>]*>turn off</);
  // Off, from an older server (no hosts field), and to another local account: no button.
  const off = line({ enabled: false, state: "off" }, false);
  assert.match(off, /off: this device does not control other devices/);
  assert.doesNotMatch(off, /droppen-aggregate/);
  assert.match(line({ enabled: false, state: "off" }), />turn on</);
});

test("long Droppen explanatory notices cap line length at 40rem", () => {
  const clockSkew = draw("linked", {
    connected: true,
    link: { refusalCode: "clock_skew", clockSkewMs: 180_000, relayClockSkewMs: 120_000, alarms: ["alarm text"] },
  });
  assert.match(clockSkew, /max-w-\[40rem\]"><p data-testid="droppen-hub-clock-skew">/);
  assert.match(clockSkew, /max-w-\[40rem\]"><p data-testid="droppen-relay-clock-skew">/);
  assert.match(clockSkew, /<p[^>]*max-w-\[40rem\][^>]*>alarm text<\/p>/);

  const foreignHtml = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <RotationNote
        rotation={{ state: "foreign" }}
        canManage
        busy={false}
        error={null}
        onFresh={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(foreignHtml, /<span class="[^"]*max-w-\[40rem\][^"]*">This device&#x27;s identity key was replaced elsewhere/);
  assert.match(foreignHtml, /<span class="[^"]*max-w-\[40rem\][^"]*">Its key here is put aside for good/);

  // Simulate non-localhost http:// so UnencryptedNote renders and verify its 40rem cap.
  const prevWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { location: { protocol: "http:", hostname: "192.168.1.50" } },
  });
  try {
    const httpHtml = draw("linked", { connected: true });
    assert.match(httpHtml, /data-testid="droppen-remote-unencrypted"[^>]*class="[^"]*max-w-\[40rem\]/);
    assert.doesNotMatch(httpHtml, /data-testid="droppen-remote-unencrypted"[^>]*class="[^"]*max-w-\[60rem\]/);
  } finally {
    if (prevWindow === undefined) delete (globalThis as { window?: unknown }).window;
    else Object.defineProperty(globalThis, "window", { configurable: true, value: prevWindow });
  }
});
