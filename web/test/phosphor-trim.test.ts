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

test("trimPhosphorDef strips unused weights from real Phosphor defs while keeping allowlisted weights", () => {
  const checkRaw = readFileSync(join(phosphorRoot, "dist/defs/Check.es.js"), "utf8");
  const checkTrimmed = trimPhosphorDef(checkRaw, "Check");
  assert.deepEqual(checkTrimmed.kept, ["regular"]);
  assert.deepEqual(checkTrimmed.removed.sort(), ["bold", "duotone", "fill", "light", "thin"]);
  assert.ok(checkTrimmed.code.length < checkRaw.length * 0.35, `expected >65% reduction (${checkTrimmed.code.length} vs ${checkRaw.length})`);
  assert.ok(!checkTrimmed.code.includes('"duotone"') && !checkTrimmed.code.includes('"bold"'));

  const winRaw = readFileSync(join(phosphorRoot, "dist/defs/WindowsLogo.es.js"), "utf8");
  const winTrimmed = trimPhosphorDef(winRaw, "WindowsLogo");
  assert.deepEqual(winTrimmed.kept.sort(), ["fill", "regular"]);
  assert.deepEqual(winTrimmed.removed.sort(), ["bold", "duotone", "light", "thin"]);
  assert.equal(allowedWeightsFor("WindowsLogoIcon").has("fill"), true);
  assert.equal(allowedWeightsFor("CheckIcon").has("fill"), false);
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

test("the real web/src codebase has zero disallowed or dynamic Phosphor weights", () => {
  assert.deepEqual(auditPhosphorWeights(webSrc), []);
});
