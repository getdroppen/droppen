// A text that sends a person somewhere ("open my devices → add a device → a
// browser or phone") names buttons and pages. The person looks for those very
// words, so each name must read as it does on the button — in all four
// languages, on every page: the app, the sign-in window and the website.
//
// What this pins: where each name is drawn (renaming the button fails here
// first); every step after "my devices" in every such text is one of those
// names, word for word, in every language; and so is a name in quotes.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { landingBundles } from "../src/features/landing/copy.js";
import i18n from "./i18n-all.js";

const SRC = fileURLToPath(new URL("../src/", import.meta.url));
const LANGS = ["zh-CN", "zh-TW", "ja"] as const;

/** Each name, and the button, tab or title that shows it. */
const DRAWN: Record<string, readonly [file: string, shown: RegExp]> = {
  "my devices": ["features/cloud/devices.tsx", /data-testid="devices-title"[^>]*>\s*\{t\("([^"]+)"\)\}/],
  "my account": ["features/cloud/devices-nav.tsx", /data-testid="account-settings"[\s\S]*?<span[^>]*>\{t\("([^"]+)"\)\}/],
  "add a device": ["features/cloud/devices.tsx", /data-testid="add-device"[\s\S]*?\{t\("([^"]+)"\)\}/],
  "a browser or phone": ["features/cloud/add-chooser.tsx", /testId: "add-browser"[^\n]*? title: t\("([^"]+)"\)/],
  "a device that runs AI": ["features/cloud/add-chooser.tsx", /testId: "add-computer"[^\n]*? title: t\("([^"]+)"\)/],
  "enter a code": ["features/cloud/add-device.tsx", /id: "code", label: t\("([^"]+)"\)/],
  "show the QR code": ["features/cloud/phone-join.tsx", /data-testid="phone-join-open"[\s\S]*?\{t\("([^"]+)"\)\}/],
  "They match: add it": ["features/cloud/phone-join.tsx", /data-testid="phone-join-match"[\s\S]*?\{t\("([^"]+)"\)\}/],
  "Not mine": ["features/cloud/phone-join.tsx", /data-testid="phone-join-not-mine"[\s\S]*?\{t\("([^"]+)"\)\}/],
  "8-digit code": ["features/cloud/pairing-screen.tsx", /id: "code", label: t\("([^"]+)"\)/],
  "new devices can join with it": ["features/cloud/account-settings.tsx", /<Switch [^\n]*? label=\{t\("([^"]+)"\)\}/],
};
const NAMES = Object.keys(DRAWN);

const files = (dir: string): string[] => readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? files(join(dir, e.name)) : /\.tsx?$/.test(e.name) ? [join(dir, e.name)] : []));
/** What every text reads in `lng`, by its English: the app's, and the website's own. */
const tables = Object.fromEntries(LANGS.map((lng) => [lng, { ...(i18n.getResourceBundle(lng, "translation") as Record<string, string>), ...landingBundles[lng] }])) as Record<string, Record<string, string>>;
const table = (lng: string) => tables[lng]!;
/** Every text the web app and the website show, as their code names it. */
const texts = [...new Set(files(SRC).filter((f) => !f.includes("/i18n/")).flatMap((f) => [...readFileSync(f, "utf8").matchAll(/"((?:[^"\\\n]|\\.)*)"/g)].map((m) => m[1]!.replace(/\\n/g, "\n"))))].filter((text) => text in table("zh-CN"));

/** The steps of a way, from "my devices" on (the tags draw a button's icon before its name: `BAR_PLACES`). */
const steps = (text: string, home: string): string[] => {
  const all = text.replace(/<\/?\w+>/g, "").split(/\s*→\s*/);
  const from = all.findIndex((s) => s.endsWith(home));
  return from < 0 ? [] : all.slice(from + 1);
};
/** What `step` names: a way's middle steps are a name and nothing else; its last one goes on with the sentence. */
const named = (step: string, last: boolean, names: readonly string[]) => [...names].sort((a, b) => b.length - a.length).find((name) => (last ? step.startsWith(name) : step === name));

test("each name is on the button, tab or title it is looked for on", () => {
  for (const [name, [file, shown]] of Object.entries(DRAWN)) assert.equal(shown.exec(readFileSync(join(SRC, file), "utf8"))?.[1], name, file);
});

test("a way from “my devices” names each button as it reads there, in every language", () => {
  const ways = texts.filter((text) => steps(text, "my devices").length > 0);
  assert.ok(ways.length >= 6, `the ways there are: ${ways.length}`);
  for (const way of ways) {
    const english = steps(way, "my devices").map((step, i, all) => {
      const name = named(step, i === all.length - 1, NAMES);
      assert.ok(name, `"${step}" is no button's name, in: ${way}`);
      return name;
    });
    for (const lng of LANGS) {
      const read = table(lng)[way]!;
      const there = steps(read, table(lng)["my devices"]!);
      const expected = english.map((name) => table(lng)[name]!);
      assert.deepEqual(there.map((step, i) => named(step, i === there.length - 1, expected)), expected, `${lng}: ${read}`);
    }
  }
});

test("a name in quotes is quoted as it reads on the button, in every language", () => {
  const quoting = texts.flatMap((text) => [...text.matchAll(/“([^”]+)”/g)].flatMap((m) => NAMES.filter((name) => name.toLowerCase() === m[1]!.toLowerCase()).map((name) => ({ text, name }))));
  assert.ok(quoting.length >= 8, `the quotes there are: ${quoting.length}`);
  for (const { text, name } of quoting) for (const lng of LANGS) assert.ok(table(lng)[text]!.includes(`「${table(lng)[name]!}」`), `${lng}: ${table(lng)[text]}`);
});

test("the 8-digit code is asked for by words that are on its button there, in every language", () => {
  const button = "No camera, or not a phone? Use an 8-digit code";
  const ways = texts.filter((text) => steps(text, "my devices").length > 0 && text.includes("8-digit code"));
  assert.ok(ways.length >= 1);
  assert.match(readFileSync(join(SRC, "features/cloud/phone-join.tsx"), "utf8"), new RegExp(`data-testid="phone-join-code"[\\s\\S]*?\\{t\\("${button.replace("?", "\\?")}"\\)\\}`));
  for (const text of [...ways, button]) for (const lng of LANGS) assert.ok(table(lng)[text]!.includes(table(lng)["8-digit code"]!), `${lng}: ${table(lng)[text]}`);
});
