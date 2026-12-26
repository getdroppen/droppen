import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../src/api/errors.js";
import {
  appActionErrorText,
  CODE_SERVER_MISSING,
  CODE_SERVER_MISSING_TITLE,
} from "../src/features/apps/code-server-missing.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { MachineLiveError } from "../src/lib/machines/live.js";
import { createClock } from "../fixtures/datasets/common.js";
import { createDefaultMockState, createMockServer } from "../fixtures/mock-transport.js";
import { makeI18n } from "./render.js";

const TABLES = { "zh-CN": zhCN, "zh-TW": zhTW, ja } as const;

function makeT(lng: string) {
  const instance = makeI18n({
    lng,
    resources: {
      en: { translation: {} },
      "zh-CN": { translation: zhCN },
      "zh-TW": { translation: zhTW },
      ja: { translation: ja },
    },
    keySeparator: false,
    nsSeparator: false,
  });
  return instance.t.bind(instance);
}

test("appActionErrorText formats every main-device connection failure and fallback in all four languages", () => {
  const cases: Array<{ name: string; err: unknown; action?: "start" | "close"; enMatch: RegExp }> = [
    {
      name: "offline",
      err: new MachineLiveError("offline", "Studio Mac", "offline", false, true),
      enMatch: /Studio Mac runs VS Code and cannot be reached right now\. Try again once it is online\./,
    },
    {
      name: "timeout while online",
      err: new MachineLiveError("timeout", "Studio Mac", "timeout", true, true),
      enMatch: /Studio Mac runs VS Code and is online, but could not be reached right now\. Try again\./,
    },
    {
      name: "timeout while offline",
      err: new MachineLiveError("timeout", "Studio Mac", "timeout", false, true),
      enMatch: /Studio Mac runs VS Code and cannot be reached right now\. Try again once it is online\./,
    },
    {
      name: "refused on full device",
      err: new MachineLiveError("refused", "Studio Mac", "refused", true, true),
      enMatch: /Studio Mac runs VS Code and does not accept changes from this device\.$/,
    },
    {
      name: "refused on limited device",
      err: new MachineLiveError("refused", "Studio Mac", "refused", true, false),
      enMatch: /Studio Mac runs VS Code and does not accept changes from this device\. On another of your devices/,
    },
    {
      name: "stale device",
      err: new MachineLiveError("stale", "Studio Mac", "stale", true, true),
      enMatch: /Studio Mac runs VS Code and is waiting for this device to be confirmed\./,
    },
    {
      name: "code_server_missing",
      err: new ApiError({ error: CODE_SERVER_MISSING }),
      enMatch: new RegExp(`^${CODE_SERVER_MISSING_TITLE}$`),
    },
    {
      name: "generic start failure",
      err: new ApiError({ error: "port busy" }),
      enMatch: /^VS Code could not be started: port busy$/,
    },
    {
      name: "generic close failure",
      err: new ApiError({ error: "process stuck" }),
      action: "close",
      enMatch: /^VS Code could not be closed: process stuck$/,
    },
  ];

  const tEn = makeT("en");
  for (const c of cases) {
    const en = appActionErrorText(c.err, tEn, c.action);
    assert.match(en, c.enMatch, `en ${c.name}: ${en}`);
    for (const lng of Object.keys(TABLES)) {
      const localized = appActionErrorText(c.err, makeT(lng), c.action);
      assert.ok(localized.trim().length > 0 && localized !== en, `${lng} must translate ${c.name}: ${localized}`);
    }
  }
});

test("preview mock transport supports POST /api/apps and DELETE /api/apps/{id}", async () => {
  const state = createDefaultMockState(createClock());
  const server = createMockServer(state, { replyDelayMs: 0 });

  const createRes = await server.transport.fetch(
    new Request("http://preview.test/api/apps", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ type: "vscode" }),
    }),
  );
  assert.equal(createRes.status, 200);
  const created = (await createRes.json()) as { id: string; type: string; title: string };
  assert.equal(created.type, "vscode");
  assert.equal(created.title, "VS Code");

  const listRes = await server.transport.fetch(new Request("http://preview.test/api/apps"));
  const listed = (await listRes.json()) as { apps: { id: string }[] };
  assert.ok(listed.apps.some((a) => a.id === created.id), "created app appears in GET /api/apps");

  const delRes = await server.transport.fetch(
    new Request(`http://preview.test/api/apps/${created.id}`, { method: "DELETE" }),
  );
  assert.equal(delRes.status, 200);

  const afterDel = (await (await server.transport.fetch(new Request("http://preview.test/api/apps"))).json()) as {
    apps: { id: string }[];
  };
  assert.ok(!afterDel.apps.some((a) => a.id === created.id), "deleted app removed from GET /api/apps");
});
