import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { choose, replaceTogether, uiFiles } from "../scripts/picture-set.mjs";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const ALL = { shot: ["app", "phone"], lang: ["en", "zh-CN"], theme: ["light", "dark"] };

test("the set is whole when it has each picture in each language and theme, not when one is asked for twice", () => {
  assert.deepEqual(choose({}, ALL), { ...ALL, whole: true });
  assert.equal(choose({ shot: ["phone", "app"], lang: ["zh-CN", "en"] }, ALL).whole, true);
  assert.deepEqual(choose({ lang: ["en", "en"] }, ALL), { ...ALL, lang: ["en"], whole: false });
  assert.equal(choose({ shot: ["app", "app"] }, ALL).whole, false);
  assert.equal(choose({ theme: ["dark", "dark"] }, ALL).whole, false);
});

test("a picture, a language or a theme there is none of stops the command before it takes anything", () => {
  for (const [option, value] of [["--shot", "app-sesion"], ["--lang", "fr"], ["--theme", "sepia"]] as const) {
    const run = spawnSync(process.execPath, [path.join(WEB, "../scripts/product-shots.mjs"), "--skip-build", "--out", path.join(os.tmpdir(), "never-made"), option, value], { encoding: "utf8" });
    assert.notEqual(run.status, 0, option);
    assert.match(run.stderr, new RegExp(`Unknown ${option} ${value}\\. One of: `), option);
  }
  assert.equal(fs.existsSync(path.join(os.tmpdir(), "never-made")), false);
});

test("a run that fails part of the way leaves every picture as it was, and one that works replaces them together", async () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "picture-set-test-"));
  try {
    const places = { tour: path.join(home, "tour"), "og.png": path.join(home, "og.png") };
    const now = () => Object.fromEntries(["tour/a", "tour/b", "og.png"].map((file) => [file, fs.readFileSync(path.join(home, file), "utf8")]));
    fs.mkdirSync(places.tour);
    for (const file of ["tour/a", "tour/b", "og.png"]) fs.writeFileSync(path.join(home, file), "old");
    let used = "";
    const make = (fails: boolean) => async (dir: string) => {
      used = dir;
      fs.mkdirSync(path.join(dir, "tour"));
      fs.writeFileSync(path.join(dir, "tour/a"), "new");
      assert.equal(now()["tour/a"], "old", "nothing is replaced while pictures are still being taken");
      if (fails) throw new Error("the second picture failed");
      fs.writeFileSync(path.join(dir, "og.png"), "new");
    };

    await assert.rejects(replaceTogether(places, make(true)), /the second picture failed/);
    assert.deepEqual(now(), { "tour/a": "old", "tour/b": "old", "og.png": "old" });
    assert.equal(fs.existsSync(used), false, "its folder is gone");

    await replaceTogether(places, make(false));
    assert.deepEqual(now(), { "tour/a": "new", "tour/b": "old", "og.png": "new" });
    assert.equal(fs.existsSync(used), false, "its folder is gone");
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("the files that tell how old the pictures are include each part of the app that can be seen in one", () => {
  const files = new Set(uiFiles(path.join(WEB, "src")));
  const seen = {
    "app-session": ["app/root-layout.tsx", "features/sessions/composer.tsx", "features/accounts/quota-bits.tsx", "features/voice-input/voice-button.tsx"],
    "app-split": ["app/pane-tree-view.tsx", "features/screens/screen-view.tsx", "features/screens/screens-rail.tsx"],
    "app-terminal": ["features/terminals/xterm-pane.tsx"],
    "cloud-devices": ["features/cloud/devices.tsx", "components/ui/button.tsx"],
    "phone-needs-you": ["features/machines/needs-you-ledger.tsx"],
    "security-pair": ["features/cloud/pairing-screen.tsx"],
  };
  for (const [picture, parts] of Object.entries(seen)) for (const part of parts) assert.ok(files.has(part), `${picture}: ${part}`);
});
