// The devices the "unconfirmed" refusal asks to open Droppen on
// (`RefusalNotice` in `features/cloud/cloud-bar.tsx`), said as the account's
// alerts say them (`formatAlertDevice`): "Name (d-…)" for a device whose name
// is known, the bare id for one whose is not, joined as before. The names are
// the alerts' own (`resolveAccountDeviceNames`), so a device that may not be
// named (pending, self-reported) stays a bare id here too.
//
// `react-dom/server` with no DOM, like the other render tests; `import * as
// React` because the test directory is outside the tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { RefusalNotice } from "../src/features/cloud/cloud-bar.js";
import { resolveAccountDeviceNames } from "../src/features/cloud/device-names.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { makeI18n, pageDraw } from "./render.js";

const i18n = makeI18n({
  lng: "en",
  resources: {
    en: { translation: {} },
    "zh-CN": { translation: cloudDevicesZhCN },
    "zh-TW": { translation: cloudDevicesZhTW },
    ja: { translation: cloudDevicesJa },
  },
  keySeparator: false,
  nsSeparator: false,
});

const draw = pageDraw(i18n);
const none = () => undefined;
const KEY = "Open Droppen once on {{devices}}: that device confirms the account's devices for this one, and this browser connects by itself afterwards.";

function unconfirmed(others: string[], names?: ReadonlyMap<string, string> | null, lng = "en"): string {
  return draw(<RefusalNotice refusal={{ kind: "unconfirmed" }} limited={false} others={others} names={names} onDevices={none} />, lng);
}

test("a device whose name is known is said as Name (id), in each language's brackets", () => {
  const names = new Map([
    ["d-laptop", "Mac · Safari"],
    ["d-phone", "iPhone · Safari"],
  ]);
  const en = unconfirmed(["d-laptop", "d-phone"], names);
  assert.ok(en.includes("Open Droppen once on Mac · Safari (d-laptop), iPhone · Safari (d-phone): that device confirms"), en);
  const zhCN = unconfirmed(["d-laptop", "d-phone"], names, "zh-CN");
  assert.ok(zhCN.includes("在 Mac · Safari（d-laptop）, iPhone · Safari（d-phone） 上打开一次 Droppen"), zhCN);
  for (const lng of ["zh-TW", "ja"]) {
    const html = unconfirmed(["d-laptop"], names, lng);
    assert.ok(html.includes("Mac · Safari（d-laptop）"), `${lng}: ${html}`);
  }
});

test("a device with no known name is said by its id alone, with no empty brackets", () => {
  const en = unconfirmed(["d-laptop", "d-phone"], new Map());
  assert.ok(en.includes("Open Droppen once on d-laptop, d-phone: that device confirms"), en);
  assert.ok(unconfirmed(["d-laptop", "d-phone"]).includes("Open Droppen once on d-laptop, d-phone:"), "no names given: the ids, as before");
  assert.doesNotMatch(en, /\(\)|（）/);
  // A name that is only the id again says nothing more than the id.
  assert.ok(unconfirmed(["d-laptop"], new Map([["d-laptop", "d-laptop"]])).includes("Open Droppen once on d-laptop:"));
  const zhCN = unconfirmed(["d-laptop"], null, "zh-CN");
  assert.ok(zhCN.includes("在 d-laptop 上打开一次 Droppen"), zhCN);
});

test("several devices: the named ones with their names, the rest by id, in the account's order", () => {
  const names = new Map([
    ["d-laptop", "Mac · Safari"],
    ["d-tablet", "iPad · Safari"],
  ]);
  const en = unconfirmed(["d-laptop", "d-phone", "d-tablet"], names);
  assert.ok(en.includes("Open Droppen once on Mac · Safari (d-laptop), d-phone, iPad · Safari (d-tablet): that device confirms"), en);
  const ja = unconfirmed(["d-laptop", "d-phone", "d-tablet"], names, "ja");
  assert.ok(ja.includes("Mac · Safari（d-laptop）, d-phone, iPad · Safari（d-tablet） で Droppen を一度開いてください"), ja);
  // A name for a device the notice does not list says nothing.
  assert.doesNotMatch(unconfirmed(["d-phone"], names), /Mac · Safari|iPad · Safari/);
});

test("the names are the alerts' own: a pending device's self-reported label stays out", () => {
  const record = (over: Record<string, unknown>) => ({ status: { type: "active" }, host: false, ranAi: false, viaRecovery: false, viaPasskey: null, addedSeq: 0, activatedSeq: 0, ...over }) as never;
  const names = resolveAccountDeviceNames({
    meDevices: [
      { id: "d-laptop", uaLabel: "Mac · Safari" },
      { id: "d-phone", uaLabel: "iPhone · Safari" },
    ],
    shellMachines: [{ key: "d-studio", name: "studio-mac" }],
    chain: {
      deviceRecord: (id: string) =>
        id === "d-laptop"
          ? record({})
          : id === "d-studio"
            ? record({ host: true, ranAi: true })
            : id === "d-phone"
              ? record({ status: { type: "pending", joinSeq: 4 }, viaPasskey: "slot-1", addedSeq: 4, activatedSeq: null })
              : undefined,
    },
  });
  const en = unconfirmed(["d-laptop", "d-studio", "d-phone"], names);
  assert.ok(en.includes("Open Droppen once on Mac · Safari (d-laptop), studio-mac (d-studio), d-phone: that device confirms"), en);
  assert.doesNotMatch(en, /iPhone/);
});

test("every language keeps the devices' placeholder and has the name's format", () => {
  for (const [name, table] of [["zh-CN", cloudDevicesZhCN], ["zh-TW", cloudDevicesZhTW], ["ja", cloudDevicesJa]] as const) {
    assert.ok(table[KEY]?.includes("{{devices}}"), `${name} keeps {{devices}}`);
    assert.equal(table["{{name}} ({{id}})"], "{{name}}（{{id}}）", `${name} says a name and its id`);
  }
});
