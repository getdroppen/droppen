// The app's language chunks (`lang-*.ts`) are grown by spreading the app's
// translation tables in a fixed order, so a key defined by two tables is
// silently resolved by that order: the later table's text wins and the other
// translation is dead weight nobody notices. This test makes the duplication
// impossible: every table has one owner per key, and the tables listed here are
// exactly the ones each language chunk merges, so a new table cannot slip in
// without being added below (and being checked for collisions).
//
// The public pages' copy tables (`features/landing/`) are not here: they are
// added at runtime with overwrite=false and are shared with the landing work,
// not merged by `lang-*.ts`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { relative } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import ts from "typescript";
import { cloudCode } from "../build/local-boot.js";
import { sourceFiles } from "./screen-text.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { crossDeviceJa, crossDeviceZhCN, crossDeviceZhTW } from "../src/i18n/cross-device.js";
import { ja } from "../src/i18n/ja.js";
import { emailSignInJa, emailSignInZhCN, emailSignInZhTW } from "../src/i18n/email-sign-in.js";
import langCloudJa from "../src/i18n/lang-cloud-ja.js";
import langCloudZhCN from "../src/i18n/lang-cloud-zh-CN.js";
import langCloudZhTW from "../src/i18n/lang-cloud-zh-TW.js";
import langJa from "../src/i18n/lang-ja.js";
import langZhCN from "../src/i18n/lang-zh-CN.js";
import langZhTW from "../src/i18n/lang-zh-TW.js";
import { linkJa, linkZhCN, linkZhTW } from "../src/i18n/link.js";
import { onboardingJa, onboardingZhCN, onboardingZhTW } from "../src/i18n/onboarding.js";
import { phoneJoinJa, phoneJoinZhCN, phoneJoinZhTW } from "../src/i18n/phone-join.js";
import { setupJa, setupZhCN, setupZhTW } from "../src/i18n/setup.js";
import { signOutJa, signOutZhCN, signOutZhTW } from "../src/i18n/sign-out.js";
import { updatesJa, updatesZhCN, updatesZhTW } from "../src/i18n/updates.js";
import { voiceJa, voiceZhCN, voiceZhTW } from "../src/i18n/voice.js";
import { welcomeJa, welcomeZhCN, welcomeZhTW } from "../src/i18n/welcome.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";

type Table = Record<string, string>;

/** Each language's tables as `lang-*.ts` merges them (link includes link-handoff). */
const TABLES: Record<"zh-CN" | "zh-TW" | "ja", Record<string, Table>> = {
  "zh-CN": {
    onboarding: onboardingZhCN,
    "cross-device": crossDeviceZhCN,
    link: linkZhCN,
    "cloud-devices": cloudDevicesZhCN,
    "email-sign-in": emailSignInZhCN,
    "phone-join": phoneJoinZhCN,
    "sign-out": signOutZhCN,
    updates: updatesZhCN,
    voice: voiceZhCN,
    setup: setupZhCN,
    welcome: welcomeZhCN,
    main: zhCN,
  },
  "zh-TW": {
    onboarding: onboardingZhTW,
    "cross-device": crossDeviceZhTW,
    link: linkZhTW,
    "cloud-devices": cloudDevicesZhTW,
    "email-sign-in": emailSignInZhTW,
    "phone-join": phoneJoinZhTW,
    "sign-out": signOutZhTW,
    updates: updatesZhTW,
    voice: voiceZhTW,
    setup: setupZhTW,
    welcome: welcomeZhTW,
    main: zhTW,
  },
  ja: {
    onboarding: onboardingJa,
    "cross-device": crossDeviceJa,
    link: linkJa,
    "cloud-devices": cloudDevicesJa,
    "email-sign-in": emailSignInJa,
    "phone-join": phoneJoinJa,
    "sign-out": signOutJa,
    updates: updatesJa,
    voice: voiceJa,
    setup: setupJa,
    welcome: welcomeJa,
    main: ja,
  },
};

const CHUNKS = {
  "zh-CN": [langZhCN, langCloudZhCN, welcomeZhCN],
  "zh-TW": [langZhTW, langCloudZhTW, welcomeZhTW],
  ja: [langJa, langCloudJa, welcomeJa],
} as const;

test("no key is defined by two translation tables", () => {
  const said: string[] = [];
  for (const [lang, tables] of Object.entries(TABLES)) {
    const owner = new Map<string, string>();
    for (const [name, table] of Object.entries(tables)) {
      for (const key of Object.keys(table)) {
        const first = owner.get(key);
        if (first === undefined) owner.set(key, name);
        else said.push(`${lang}: ${JSON.stringify(key)} in ${first} and ${name}`);
      }
    }
  }
  assert.deepEqual(said, []);
});

test("the tables listed are exactly the ones each language's boot and on-demand chunks merge, with no overlap", () => {
  for (const [lang, tables] of Object.entries(TABLES)) {
    const union = new Set(Object.values(tables).flatMap((table) => Object.keys(table)));
    const chunks = CHUNKS[lang as keyof typeof CHUNKS];
    const seen = new Set<string>();
    const dupes: string[] = [];
    for (const chunk of chunks) {
      for (const key of Object.keys(chunk)) {
        if (seen.has(key)) dupes.push(key);
        seen.add(key);
      }
    }
    assert.deepEqual(dupes, [], `${lang} has no duplicate keys across split chunks`);
    assert.deepEqual([...union].sort(), [...seen].sort(), lang);
  }
});

test("every table translates the same keys in all three languages", () => {
  for (const name of Object.keys(TABLES["zh-CN"])) {
    const keys = Object.keys(TABLES["zh-CN"][name]).sort();
    for (const lang of ["zh-TW", "ja"] as const) {
      assert.deepEqual(Object.keys(TABLES[lang][name]).sort(), keys, `${name}: ${lang}`);
    }
  }
});

test("on-demand cloud and welcome translation keys are not referenced via t() by local boot/app modules", () => {
  // Static guard covering direct `t("literal")` calls (indirect lookups via
  // constant tables such as `STEP_LABEL` are verified by table-partition tests).
  const srcRoot = fileURLToPath(new URL("../src", import.meta.url));
  const cloudOnlyKeys = new Set(Object.keys(langCloudZhCN));
  const welcomeOnlyKeys = new Set(Object.keys(welcomeZhCN));

  // Public landing/site pages do not load `lang-cloud-*`, so exclude `features/landing/`.
  const isCloudFile = (rel: string) => cloudCode(`/src/${rel}`) !== null && !rel.startsWith("features/landing/");
  // Only modules mounted exclusively inside `/welcome` may rely on `lang-welcome-*`
  // (`bars.tsx`, `settings-section.tsx`, `toast.tsx`, etc. render outside `/welcome` and are checked).
  const WELCOME_ONLY_FILES = new Set([
    "features/setup/welcome-view.tsx",
    "features/setup/screens.tsx",
    "features/setup/frame.tsx",
    "features/setup/tool-card.tsx",
    "features/setup/tools-advanced.tsx",
    "features/setup/tools-model.ts",
    "features/setup/tools-parts.tsx",
    "features/setup/tools-step.tsx",
    "features/setup/where-sign-in.tsx",
    "features/setup/first-model.ts",
    "features/setup/first-session.ts",
    "features/setup/first-step.tsx",
  ]);
  const isWelcomeFile = (rel: string) => WELCOME_ONLY_FILES.has(rel);
  const isI18nFile = (rel: string) => rel.startsWith("i18n/");

  const violations: string[] = [];
  for (const fullPath of sourceFiles(srcRoot)) {
    const rel = relative(srcRoot, fullPath).replace(/\\/g, "/");
    if (isI18nFile(rel)) continue;
    const source = readFileSync(fullPath, "utf8");
    const kind = rel.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(rel, source, ts.ScriptTarget.Latest, true, kind);
    const visit = (node: ts.Node) => {
      if (ts.isCallExpression(node) && node.arguments.length >= 1) {
        const callee = node.expression;
        const isT =
          (ts.isIdentifier(callee) && (callee.text === "t" || callee.text === "tr")) ||
          (ts.isPropertyAccessExpression(callee) && callee.name.text === "t");
        if (isT) {
          const arg0 = node.arguments[0]!;
          if (ts.isStringLiteral(arg0) || ts.isNoSubstitutionTemplateLiteral(arg0)) {
            const key = arg0.text;
            if (cloudOnlyKeys.has(key) && !isCloudFile(rel)) {
              violations.push(`${rel}: t(${JSON.stringify(key)}) is only in lang-cloud-*`);
            }
            if (welcomeOnlyKeys.has(key) && !isWelcomeFile(rel)) {
              violations.push(`${rel}: t(${JSON.stringify(key)}) is only in lang-welcome-*`);
            }
          }
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(sf);
  }
  assert.deepEqual(violations, []);
});
