// Owner-supplied placeholders must render as marked values and match web/owner-placeholders.txt;
// release_text_owner_placeholders prevents shipping an unresolved placeholder.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { landingBundles } from "../src/features/landing/copy.js";
import { marked, PLACEHOLDER } from "../src/features/landing/page-kit.js";
import PrivacyPage, { PROVIDER_LOG_DAYS } from "../src/features/landing/privacy.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { makeI18n } from "./render.js";

const app = { "zh-CN": { ...cloudDevicesZhCN, ...zhCN }, "zh-TW": { ...cloudDevicesZhTW, ...zhTW }, ja: { ...cloudDevicesJa, ...ja } };
const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;
const i18n = makeI18n({
  lng: "en",
  resources: {
    en: { translation: {} },
    ...Object.fromEntries((["zh-CN", "zh-TW", "ja"] as const).map((lng) => [lng, { translation: { ...landingBundles[lng], ...app[lng] } }]))
  },
  keySeparator: false,
  nsSeparator: false
});

Object.assign(globalThis, { location: { search: "", pathname: "/privacy", origin: "https://droppen.app", hash: "" } });

function draw(lng: string): string {
  void i18n.changeLanguage(lng);
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <PrivacyPage />
    </I18nextProvider>,
  );
}

const unmarked = (html: string) => html.replace(/<mark data-placeholder=""[^>]*>[^<]*<\/mark>/g, "");

test("a placeholder is a value in capitals and brackets, marked where it is said; a filled-in period is plain", () => {
  assert.match("[BACKUP RETENTION]", PLACEHOLDER);
  assert.doesNotMatch("30 days", PLACEHOLDER);
  assert.equal(marked("after 30 days."), "after 30 days.");
  const html = renderToStaticMarkup(<p>{marked("after [BACKUP RETENTION].")}</p>);
  assert.match(html, /^<p>after <mark data-placeholder=""[^>]*>\[BACKUP RETENTION\]<\/mark>\.<\/p>$/);
});

test("provider logs and database backups expiry are stated on the notice in every language, and no placeholder is left unmarked", () => {
  assert.equal(PROVIDER_LOG_DAYS, 30);
  const said = {
    en: ["expire within 30 days", "database provider&#x27;s backup schedule"],
    "zh-CN": ["会在 30 天内过期", "按数据库服务商的备份周期过期"],
    "zh-TW": ["會在 30 天內過期", "依資料庫服務商的備份週期過期"],
    ja: ["30 日以内に期限切れ", "データベース事業者のバックアップ周期に従って期限切れ"],
  };
  for (const lng of LANGS) {
    const html = draw(lng);
    for (const part of said[lng]) assert.ok(html.includes(part), `${lng}: missing ${part}`);
    assert.doesNotMatch(html, PLACEHOLDER, `${lng}: no placeholder on the notice`);
    assert.doesNotMatch(unmarked(html), PLACEHOLDER, `${lng}: a placeholder unmarked`);
  }
});

/** Every file under `dir`. */
function files(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? files(path) : [path];
  });
}

test("every owner placeholder the source writes is on the list a release checks its build against", () => {
  const root = fileURLToPath(new URL("..", import.meta.url));
  const listed = readFileSync(join(root, "owner-placeholders.txt"), "utf8")
    .split("\n")
    .map((l) => l.replace(/\r$/, ""))
    .filter((l) => l !== "" && !l.startsWith("#"));
  for (const marker of listed) assert.match(marker, new RegExp(`^${PLACEHOLDER.source}$`), `listed: ${marker}`);
  assert.ok(listed.includes("[BACKUP RETENTION]"));
  // A placeholder is a string literal of the source that is one: "[IN CAPITALS]" (comments aside).
  const written = new Set<string>();
  for (const file of files(join(root, "src")).filter((f) => /\.(ts|tsx)$/.test(f))) {
    for (const line of readFileSync(file, "utf8").split("\n")) {
      if (/^\s*(\/\/|\*|\/\*)/.test(line)) continue;
      for (const m of line.matchAll(new RegExp(`"(${PLACEHOLDER.source})"`, "g"))) written.add(m[1]);
    }
  }
  for (const marker of written) assert.ok(listed.includes(marker), `${marker} is in the source but not in web/owner-placeholders.txt`);
});
