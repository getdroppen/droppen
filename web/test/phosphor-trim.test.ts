// Build-time Phosphor icon weight trimming and call-site guard (`build/phosphor-trim.ts`):
// strips unused weights (~84% of icon def bytes) and fails the build if `src/`
// uses a stripped or dynamic weight, or if Phosphor's def format drifts.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  allowedWeightsFor,
  auditPhosphorSource,
  auditPhosphorWeights,
  trimPhosphorDef,
} from "../build/phosphor-trim.js";

const require = createRequire(import.meta.url);
const phosphorRoot = dirname(require.resolve("@phosphor-icons/react/package.json"));
const webSrc = fileURLToPath(new URL("../src", import.meta.url));

test("trimPhosphorDef strips unused weights from real Phosphor defs while keeping allowlisted weights and falling back to regular at runtime", () => {
  const checkRaw = readFileSync(join(phosphorRoot, "dist/defs/Check.es.js"), "utf8");
  const checkTrimmed = trimPhosphorDef(checkRaw, "Check");
  assert.deepEqual(checkTrimmed.kept, ["regular"]);
  assert.deepEqual(checkTrimmed.removed.sort(), ["bold", "duotone", "fill", "light", "thin"]);
  assert.ok(checkTrimmed.code.length < checkRaw.length * 0.35, `expected >65% reduction (${checkTrimmed.code.length} vs ${checkRaw.length})`);
  assert.ok(!checkTrimmed.code.includes('"duotone"') && !checkTrimmed.code.includes('"bold"'));

  // Evaluate trimmed Map: stripped weights fall back to `regular` instead of returning undefined (blank SVG).
  const evalMap = (src: string): Map<string, unknown> => {
    const reactIdent = /^import\s+(?:\*\s+as\s+)?(\w+)\s+from\s+["']react["']/m.exec(src)?.[1] ?? "React";
    const body = src
      .replace(/^import[^;]+;?\n?/gm, "")
      .replace(/export\s*\{\s*(\w+)\s+as\s+default\s*\};?/, "return $1;")
      .replace(/export\s+default\s+/, "return ");
    const fakeReact = { createElement: (tag: string, props: unknown, ...children: unknown[]) => ({ tag, props, children }), Fragment: "Fragment" };
    return new Function(reactIdent, body)(fakeReact) as Map<string, unknown>;
  };
  const checkMap = evalMap(checkTrimmed.code);
  assert.ok(checkMap.get("regular"), "regular weight kept");
  assert.equal(checkMap.get("bold"), checkMap.get("regular"), "stripped weight falls back to regular instead of undefined");
  assert.equal(checkMap.get("fill"), checkMap.get("regular"), "any missing weight falls back to regular");

  const winRaw = readFileSync(join(phosphorRoot, "dist/defs/WindowsLogo.es.js"), "utf8");
  const winTrimmed = trimPhosphorDef(winRaw, "WindowsLogo");
  assert.deepEqual(winTrimmed.kept.sort(), ["fill", "regular"]);
  assert.deepEqual(winTrimmed.removed.sort(), ["bold", "duotone", "light", "thin"]);
  assert.equal(allowedWeightsFor("WindowsLogoIcon").has("fill"), true);
  assert.equal(allowedWeightsFor("CheckIcon").has("fill"), false);
  const winMap = evalMap(winTrimmed.code);
  assert.notEqual(winMap.get("fill"), winMap.get("regular"), "allowlisted fill weight stays distinct from regular");
  assert.equal(winMap.get("duotone"), winMap.get("regular"), "stripped duotone falls back to regular");
});

test("trimPhosphorDef throws loudly on unexpected def format or missing allowlisted weight", () => {
  assert.throws(() => trimPhosphorDef("export default {};", "Broken"), /expected new Map/);
  assert.throws(
    () => trimPhosphorDef('const e = new Map([["bold", null]]); export default e;', "Missing", new Set(["regular"])),
    /allowlisted weight\(s\) not found in def: regular/,
  );
});

test("auditPhosphorSource allows regular and allowlisted weights, and rejects stripped or dynamic weights", () => {
  const ok = `
    import { CheckIcon, WindowsLogoIcon, IconContext } from "@phosphor-icons/react";
    import { ICON_CONTEXT } from "@/lib/icon";
    export const Demo = () => (
      <IconContext.Provider value={ICON_CONTEXT}>
        <CheckIcon />
        <CheckIcon weight="regular" />
        <WindowsLogoIcon weight="fill" />
      </IconContext.Provider>
    );
  `;
  assert.deepEqual(auditPhosphorSource("demo.tsx", ok), []);

  const disallowedStatic = `
    import { CheckIcon } from "@phosphor-icons/react";
    export const Bad = () => <CheckIcon weight="bold" />;
  `;
  const vStatic = auditPhosphorSource("bad.tsx", disallowedStatic);
  assert.equal(vStatic.length, 1);
  assert.match(vStatic[0]!, /CheckIcon weight="bold".*stripped at build time/);

  const dynamicWeight = `
    import { CheckIcon } from "@phosphor-icons/react";
    export const Bad = ({ active }: { active: boolean }) => <CheckIcon weight={active ? "fill" : "regular"} />;
  `;
  const vDynamic = auditPhosphorSource("dyn.tsx", dynamicWeight);
  assert.equal(vDynamic.length, 1);
  assert.match(vDynamic[0]!, /dynamic Phosphor weight/);

  const badContext = `
    import { IconContext } from "@phosphor-icons/react";
    export const Bad = () => <IconContext.Provider value={{ weight: "duotone" }} />;
  `;
  const vContext = auditPhosphorSource("ctx.tsx", badContext);
  assert.equal(vContext.length, 1);
  assert.match(vContext[0]!, /IconContext\.Provider sets a non-default Phosphor weight/);

  const badDefault = `export const ICON_WEIGHT = "light" as const;`;
  const vDefault = auditPhosphorSource("lib/icon.ts", badDefault);
  assert.equal(vDefault.length, 1);
  assert.match(vDefault[0]!, /ICON_WEIGHT must be one of DEFAULT_PHOSPHOR_WEIGHTS/);
});

test("auditPhosphorSource catches spread props, createElement/jsx, member tags, React 19 IconContext, and local ComponentType", () => {
  // 1. Spread props onto a Phosphor icon without a trailing allowlisted weight override
  const spreadBad = `
    import { CheckIcon } from "@phosphor-icons/react";
    const p = { weight: "bold" as const };
    export const Bad = () => <CheckIcon {...p} />;
  `;
  assert.equal(auditPhosphorSource("spread-bad.tsx", spreadBad).length, 1);

  // Spread before an explicit allowlisted weight (like PlatformMark) is allowed,
  // while spread AFTER weight="fill" is flagged because the spread could override it.
  const spreadSafe = `
    import { WindowsLogoIcon } from "@phosphor-icons/react";
    export const Ok = (props: Record<string, unknown>) => <WindowsLogoIcon {...props} weight="fill" />;
  `;
  assert.deepEqual(auditPhosphorSource("spread-safe.tsx", spreadSafe), []);
  const spreadOverridesWeight = `
    import { WindowsLogoIcon } from "@phosphor-icons/react";
    export const Bad = (props: Record<string, unknown>) => <WindowsLogoIcon weight="fill" {...props} />;
  `;
  assert.equal(auditPhosphorSource("spread-override.tsx", spreadOverridesWeight).length, 1);

  // 2. createElement / jsx calls
  const createElBad = `
    import { createElement } from "react";
    import { CheckIcon } from "@phosphor-icons/react";
    export const Bad = () => createElement(CheckIcon, { weight: "bold" });
  `;
  assert.equal(auditPhosphorSource("create-el.tsx", createElBad).length, 1);
  const jsxFactoryBad = `
    import { jsx } from "react/jsx-runtime";
    import { CheckIcon } from "@phosphor-icons/react";
    export const Bad = () => jsx(CheckIcon, { weight: "duotone" });
  `;
  assert.equal(auditPhosphorSource("jsx-factory.tsx", jsxFactoryBad).length, 1);

  // 3. Property-access JSX tag (<item.Icon weight="bold" />)
  const memberTagBad = `
    import { CheckIcon } from "@phosphor-icons/react";
    const item = { Icon: CheckIcon };
    export const Bad = () => <item.Icon weight="bold" />;
  `;
  assert.equal(auditPhosphorSource("member-tag.tsx", memberTagBad).length, 1);

  // 4. React 19 <IconContext value={{ weight: "bold" }}> (without .Provider)
  const react19ContextBad = `
    import { IconContext } from "@phosphor-icons/react";
    export const Bad = () => <IconContext value={{ weight: "bold" }} />;
  `;
  assert.equal(auditPhosphorSource("ctx19.tsx", react19ContextBad).length, 1);

  // 5. Local ComponentType with no @phosphor-icons/react import in the file
  const localComponentBad = `
    import type { ComponentType } from "react";
    export const Bad = ({ Icon }: { Icon: ComponentType<{ weight?: string }> }) => <Icon weight="fill" />;
  `;
  assert.equal(auditPhosphorSource("local-comp.tsx", localComponentBad).length, 1);

  // 6. Non-icon UI components using their own `weight` prop (typography/charts) must not false-positive
  const nonIconComponents = `
    import { createElement } from "react";
    export const Ok = ({ w }: { w: number }) => (
      <>
        <Text weight="semibold">Title</Text>
        <Text weight="bold">Strong</Text>
        <Bar weight={w} />
        {createElement(Text, { weight: "semibold" })}
        {createElement(Bar, { weight: w })}
      </>
    );
  `;
  assert.deepEqual(auditPhosphorSource("non-icon.tsx", nonIconComponents), []);
});

test("the real web/src codebase has zero disallowed or dynamic Phosphor weights", () => {
  assert.deepEqual(auditPhosphorWeights(webSrc), []);
});
