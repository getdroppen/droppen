// Test the live audit's real CLI: `node --test scripts/ui-audit/run.test.mjs`.
// Set UI_AUDIT_CHANNEL=chrome when Playwright's bundled Chromium is not installed.

import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { cornerProblems, inspectVisualInvariants, RADIUS_LADDER, RULES } from "./lib/invariants.mjs";

const execFileAsync = promisify(execFile);
const script = fileURLToPath(new URL("./run.mjs", import.meta.url));

test("a hash URL is measured from the same top position as its first screenshot", { timeout: 30_000 }, async () => {
  const out = mkdtempSync(join(tmpdir(), "droppen-ui-audit-test-"));
  const server = createServer((_request, response) => {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(`<!doctype html>
      <html><head><title>Audit fixture</title></head>
      <body style="margin:0">
        <h1 style="margin:0">Audit top</h1>
        <div style="height:1600px"></div>
        <h2 id="target">Hash target</h2>
      </body></html>`);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");

  try {
    const address = server.address();
    assert.ok(address && typeof address === "object");
    await execFileAsync(process.execPath, [script, "--check", "--viewport", "mobile", "--url", `http://127.0.0.1:${address.port}/#target`, "--out", out]);
    const [result] = JSON.parse(readFileSync(join(out, "measurements.json"), "utf8"));
    const heading = result.controls.find((control) => control.tag === "H1" && control.text === "Audit top");
    assert.ok(heading, "the live audit measured the fixture's H1");
    assert.equal(heading.rect.y, 0, "measurements must be taken after the hash scroll is reset");
  } finally {
    server.close();
    await once(server, "close");
    rmSync(out, { recursive: true, force: true });
  }
});

async function getClosedPort() {
  const probe = createServer();
  probe.listen(0, "127.0.0.1");
  await once(probe, "listening");
  const address = probe.address();
  assert.ok(address && typeof address === "object");
  const { port } = address;
  probe.close();
  await once(probe, "close");
  return port;
}

for (const mode of [
  { label: "--check mode", extraArgs: ["--check"] },
  { label: "default report mode", extraArgs: [] },
]) {
  test(`an audit step crash reports ERROR (never PASS) and exits non-zero in ${mode.label}`, { timeout: 30_000 }, async () => {
    const out = mkdtempSync(join(tmpdir(), "droppen-ui-audit-crash-test-"));
    const port = await getClosedPort();

    try {
      let failed = null;
      try {
        await execFileAsync(process.execPath, [
          script,
          ...mode.extraArgs,
          "--viewport",
          "mobile",
          "--url",
          `http://127.0.0.1:${port}/`,
          "--out",
          out,
        ]);
      } catch (err) {
        failed = err;
      }

      assert.ok(failed, "process must exit non-zero when an audit step crashes");
      assert.notEqual(failed.code, 0, "exit code must be non-zero");

      const stdout = String(failed.stdout ?? "");
      const stderr = String(failed.stderr ?? "");
      const combined = `${stdout}\n${stderr}`;
      const report = readFileSync(join(out, "report.txt"), "utf8");

      assert.doesNotMatch(stdout, /\bPASS\b/, `stdout must never print PASS on crash:\n${stdout}`);
      assert.doesNotMatch(report, /\bPASS\b/, `report.txt must never print PASS on crash:\n${report}`);
      assert.match(report, /\b(ERROR|FAIL)\b/, `report.txt must report ERROR or FAIL:\n${report}`);
      assert.match(report, /live \(auditLive\).*mobile/i, `report.txt must name the crashed step and viewport:\n${report}`);
      assert.match(report, /ERR_CONNECTION_REFUSED|net::/i, `report.txt must include the error reason:\n${report}`);
      assert.match(combined, /\b(ERROR|FAIL)\b/, `CLI output must report ERROR or FAIL:\n${combined}`);
    } finally {
      rmSync(out, { recursive: true, force: true });
    }
  });
}

test("V1: a corner on the ladder passes; off it, or over 8px, it does not", () => {
  const box = { w: 40, h: 20 };
  for (const r of RADIUS_LADDER) assert.equal(RULES.radiusProblem(`${r}px`, box), null, `${r}px`);
  assert.equal(RULES.radiusProblem("4px 6px", box), null, "an elliptical corner of two steps");
  assert.equal(RULES.radiusProblem("1px", box), "radius-off-ladder");
  assert.equal(RULES.radiusProblem("7px", box), "radius-off-ladder");
  assert.equal(RULES.radiusProblem("12px", box), "radius-over-ladder");
  assert.equal(RULES.radiusProblem("999px", box), "radius-over-ladder", "a capsule");
  assert.equal(RULES.radiusProblem("3.35544e+07px", box), "radius-over-ladder", "rounded-full off a [data-shape]");
  assert.equal(RULES.radiusProblem("50%", box), "radius-over-ladder");
  // Every axis counts: a percentage is of the width across and the height down.
  assert.deepEqual(RULES.cornerValues("10%", { w: 40, h: 200 }), [4, 20]);
  assert.equal(RULES.radiusProblem("10%", { w: 40, h: 200 }), "radius-over-ladder", "4px across, 20px down");
  assert.equal(RULES.radiusProblem("4px 12px", box), "radius-over-ladder", "the vertical radius too");
  assert.equal(RULES.radiusProblem("5%", { w: 80, h: 80 }), null, "4px both ways");
  // What cannot be read is reported, never taken for a square corner.
  assert.equal(RULES.radiusProblem("calc(50% + 2px)", box), "radius-unparsed");
  assert.equal(RULES.radiusProblem("4px calc(10% - 1px)", box), "radius-unparsed");
  assert.equal(RULES.radiusProblem("0.5em", box), "radius-unparsed");
  assert.equal(RULES.cornerValues("calc(50% + 2px)", box), null);
});

test("drawn corners: radii that overlap shrink together, and only a small circle or pill is round-ended", () => {
  const all = (r) => ({ tl: r, tr: r, br: r, bl: r });
  const pill = RULES.drawnCorners(all("3.35544e+07px"), { w: 24, h: 4 });
  assert.deepEqual(pill.tl.map((n) => +n.toFixed(3)), [2, 2], "rounded-full on a 4px tick");
  assert.equal(RULES.roundEnded(pill, { w: 24, h: 4 }), true);
  assert.equal(RULES.roundEnded(RULES.drawnCorners(all("50%"), { w: 6, h: 6 }), { w: 6, h: 6 }), true, "a 6px dot");
  assert.equal(RULES.roundEnded(RULES.drawnCorners(all("50%"), { w: 40, h: 40 }), { w: 40, h: 40 }), false, "too big to be a dot");
  assert.equal(RULES.roundEnded(RULES.drawnCorners(all("4px"), { w: 40, h: 20 }), { w: 40, h: 20 }), false, "a 4px corner");
  assert.deepEqual(RULES.drawnCorners(all("4px 6px"), { w: 40, h: 20 }).br, [4, 6]);
  assert.equal(RULES.drawnCorners({ ...all("4px"), br: "calc(1px + 1%)" }, { w: 40, h: 20 }), null);
});

test("V2: a drop shadow is one of the elevation tokens; strokes and empty layers are not elevation", () => {
  const card = "rgba(0, 0, 0, 0.65) 0px 14px 32px -14px";
  const tokens = [RULES.elevation(card), RULES.elevation("rgba(0, 0, 0, 0.75) 0px 28px 64px -16px")];
  const empty = "rgba(0, 0, 0, 0) 0px 0px 0px 0px";
  assert.equal(RULES.shadowProblem(`${empty}, ${empty}, ${empty}, ${empty}, ${card}`, tokens), null, "Tailwind's `shadow-card`");
  assert.equal(RULES.shadowProblem("none", tokens), null);
  assert.equal(RULES.shadowProblem("rgb(52, 59, 67) 0px 0px 0px 1px inset", tokens), null, "an inset stroke");
  assert.equal(RULES.shadowProblem("rgb(242, 162, 12) 2px 0px 0px 0px inset", tokens), null, "a state edge");
  assert.equal(RULES.shadowProblem("rgb(15, 17, 21) 0px 0px 0px 1px", tokens), null, "a ring");
  assert.equal(RULES.shadowProblem("rgba(0, 0, 0, 0.35) 0px 24px 60px -28px", tokens), "shadow-not-token");
  assert.equal(RULES.shadowProblem(`${card}, rgba(0, 0, 0, 0.5) 0px 2px 6px -2px`, tokens), "shadow-not-token", "a token plus a layer of its own");
});

test("V2: the desktop canvas's ring is a stroke and its shadow is the panel token", () => {
  const panel = "rgba(0, 0, 0, 0.5) 0px 1px 3px 0px";
  const empty = "rgba(0, 0, 0, 0) 0px 0px 0px 0px";
  const canvas = `${empty}, ${empty}, ${empty}, rgb(98, 101, 110) 0px 0px 0px 1px, ${panel}`;
  const cardAndPopover = [RULES.elevation("rgba(0, 0, 0, 0.65) 0px 14px 32px -14px"), RULES.elevation("rgba(0, 0, 0, 0.75) 0px 28px 64px -16px")];
  assert.equal(RULES.elevation(canvas), RULES.elevation(panel), "the ring is not elevation");
  assert.equal(RULES.shadowProblem(canvas, [...cardAndPopover, RULES.elevation(panel)]), null, "Tailwind's `ring-1 shadow-panel`");
  assert.equal(RULES.shadowProblem(canvas, cardAndPopover), "shadow-not-token", "not without the panel token");
});

test("nesting: a box in another's corner is concentric; one clear of the curve is free", () => {
  const outer = { x: 0, y: 0, w: 400, h: 120 };
  const at = (inset) => ({ x: inset, y: inset, w: 100, h: 40 });
  const verdict = ({ nested, concentric }) => ({ nested, concentric });
  // The composer's tray 8 = card 5 + 3, a select's popup 6 = row 4 + 2.
  assert.deepEqual(verdict(RULES.nesting(outer, at(3), 8, 5, "tl")), { nested: true, concentric: true });
  assert.deepEqual(verdict(RULES.nesting(outer, at(2), 6, 4, "tl")), { nested: true, concentric: true });
  // Too round inside: 14 against 9, 6px in.
  assert.deepEqual(verdict(RULES.nesting(outer, at(6), 14, 9, "tl")), { nested: true, concentric: false });
  // 8 = 4 + 4 on one axis only.
  assert.deepEqual(verdict(RULES.nesting(outer, { x: 4, y: 6, w: 50, h: 30 }, 8, 4, "tl")), { nested: true, concentric: false });
  // A square box in the corner.
  assert.deepEqual(verdict(RULES.nesting(outer, at(0), 6, 0, "tl")), { nested: true, concentric: false });
  // Both axes: a 4px × 6px corner 2px inside a 6px one fits across but not down; 6 × 8 around 4 × 6 fits both.
  assert.deepEqual(verdict(RULES.nesting(outer, at(2), 6, [4, 6], "tl")), { nested: true, concentric: false });
  assert.deepEqual(verdict(RULES.nesting(outer, at(2), [6, 8], [4, 6], "tl")), { nested: true, concentric: true });
  assert.equal(RULES.nesting(outer, at(2), 6, 6, "tl").want, 4, "the corner it should have");
  // The send key 8px in from a 5px card corner, and a full-width row 7px under a 6px one: no shared curve.
  assert.equal(RULES.nesting(outer, at(8), 5, 5, "tl").nested, false);
  assert.equal(RULES.nesting(outer, { x: 1, y: 7, w: 398, h: 32 }, 6, 0, "tl").nested, false);
  // The far corners measure from the far edges.
  const br = RULES.nesting(outer, { x: 297, y: 77, w: 100, h: 40 }, 8, 5, "br");
  assert.deepEqual([br.dx, br.dy, br.nested, br.concentric], [3, 3, true, true]);
});

test("in a page, V1/V2 report off-ladder corners, corners that are not concentric and stray shadows", { timeout: 60_000 }, async () => {
  const { chromium } = createRequire(fileURLToPath(new URL("../../e2e/package.json", import.meta.url)))("@playwright/test");
  const channel = process.env.UI_AUDIT_CHANNEL;
  const browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });
  try {
    const page = await browser.newPage();
    await page.setContent(`<style>
        :root { --shadow-card: 0 14px 32px -14px rgb(0 0 0 / 0.65); --shadow-popover: 0 28px 64px -16px rgb(0 0 0 / 0.75); }
        div { box-sizing: border-box; width: 200px; }
        .tray { padding: 3px; border-radius: 8px; background: #0b0b0e; box-shadow: var(--shadow-card); }
        .card { height: 60px; border-radius: 5px; background: #1b1c21; }
        .pop { padding: 2px; border-radius: 6px; background: #1c1d22; }
        .row { height: 30px; border-radius: 6px; background: #2b2c31; }
        .fill { height: 20px; background: #f5f5f6; }
      </style>
      <main data-fixture-root>
        <div class="tray"><div class="card" data-testid="card"></div></div>
        <div class="pop"><div class="row" data-testid="row-too-round"></div></div>
        <div class="pop" style="padding: 0; overflow: hidden"><div class="fill" data-testid="clipped"></div></div>
        <div class="pop" style="padding: 0; overflow: hidden; border: 1px solid #333"><div class="fill" style="width: auto" data-testid="clipped-in-line"></div></div>
        <div class="pop" style="overflow: hidden"><div class="fill" style="width: auto" data-testid="inset-square"></div></div>
        <div class="pop" style="padding: 0"><div class="fill" data-testid="square-in-corner"></div></div>
        <div class="pop"><div class="row" style="width: auto; border-radius: 4px / 6px" data-testid="elliptical"></div></div>
        <div class="pop" style="padding: 1px; border: 1px solid #333"><div class="row" style="width: auto; border-radius: 4px" data-testid="menu-row"></div></div>
        <div class="pop" style="padding: 0"><div class="fill" style="background: #1c1d22" data-testid="same-surface"></div></div>
        <button style="border-radius: 7px" data-testid="off-ladder">a</button>
        <button style="border-radius: 999px" data-testid="capsule">b</button>
        <span data-shape="dot" style="display: inline-block; width: 6px; height: 6px; border-radius: 9999px; background: #3fd97a"></span>
        <span data-shape="dot" style="display: inline-block; width: 6px; height: 6px; border-radius: 9999px; background: #3fd97a; box-shadow: 0 2px 4px rgb(0 0 0 / 0.4)" data-testid="dot-shadow"></span>
        <div data-shape="" style="width: 40px; height: 40px; background: #111"><div style="width: 20px; height: 20px; border-radius: 7px; background: #333" data-testid="marked-descendant"></div></div>
        <div data-shape="" style="width: 40px; height: 40px; border-radius: 50%; background: #222" data-testid="big-round"></div>
        <div style="width: 40px; height: 200px; border-radius: 10%; background: #222" data-testid="tall-percent"></div>
        <button style="border-radius: calc(50% + 2px)" data-testid="calc">c</button>
        <div style="height: 40px; box-shadow: 0 24px 60px -28px rgb(0 0 0 / 0.35)" data-testid="stray-shadow"></div>
        <div style="height: 40px; box-shadow: var(--shadow-popover)" data-testid="popover"></div>
      </main>`);
    const { invalidRadiusShadow } = await inspectVisualInvariants(page);
    assert.deepEqual(
      Object.fromEntries(invalidRadiusShadow.map((p) => [p.id, p.rule])),
      {
        "row-too-round": "not-concentric",
        "inset-square": "not-concentric",
        "square-in-corner": "not-concentric",
        elliptical: "not-concentric",
        "off-ladder": "radius-off-ladder",
        capsule: "radius-over-ladder",
        "dot-shadow": "shadow-not-token",
        "marked-descendant": "radius-off-ladder",
        "big-round": "radius-over-ladder",
        "tall-percent": "radius-over-ladder",
        calc: "radius-unparsed",
        "stray-shadow": "shadow-not-token",
      },
      JSON.stringify(invalidRadiusShadow),
    );
    const tooRound = invalidRadiusShadow.find((p) => p.id === "row-too-round");
    assert.deepEqual([tooRound.inset, tooRound.want], [[2, 2], 4], "the corner it should have: the outer 6 less its 2px inset");
    assert.deepEqual(invalidRadiusShadow.find((p) => p.id === "inset-square").inset, [2, 2], "2px in, so the clip's curve does not reach it whole");
  } finally {
    await browser.close();
  }
});

test("V1 on one control: each corner from its longhand at the control's size, never the shorthand", { timeout: 60_000 }, async () => {
  const { chromium } = createRequire(fileURLToPath(new URL("../../e2e/package.json", import.meta.url)))("@playwright/test");
  const channel = process.env.UI_AUDIT_CHANNEL;
  const browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });
  try {
    const page = await browser.newPage();
    // The no-copy box's markup, as `checks/sessions.mjs` finds it.
    await page.setContent(`<style>[data-composer] { box-sizing: border-box; width: 200px; height: 40px; border: 1px solid #333; }</style>
      <main data-fixture-root>
        <div data-audit-row="percent"><div data-composer style="border-radius: 50%"></div></div>
        <div data-audit-row="top-only"><div data-composer style="border-radius: 6px 6px 0 0"></div></div>
        <div data-audit-row="percent-on-ladder"><div data-composer style="height: 100px; border-radius: 2%"></div></div>
        <div data-audit-row="one-off"><div data-composer style="border-radius: 6px 6px 7px 0"></div></div>
        <span data-shape="" data-testid="dot" style="display: inline-block; width: 8px; height: 8px; border-radius: 50%"></span>
      </main>`);
    const row = (name) => cornerProblems(page, `[data-audit-row=${JSON.stringify(name)}] [data-composer]`);
    const percent = await row("percent");
    assert.deepEqual(
      percent.map((p) => [p.problem, p.box]),
      [["radius-over-ladder", { w: 200, h: 40 }]],
      "50% of the box it is drawn on, not of nothing",
    );
    assert.deepEqual(await row("top-only"), [], "square below, 6px above: each corner on the ladder");
    const shorthand = await page.evaluate(() => getComputedStyle(document.querySelector('[data-audit-row="top-only"] [data-composer]')).borderRadius);
    assert.equal(shorthand, "6px 6px 0px 0px");
    assert.equal(RULES.radiusProblem(shorthand, { w: 200, h: 40 }), "radius-unparsed", "the shorthand is four corners, not one");
    assert.deepEqual(await row("percent-on-ladder"), [], "2% of 200 by 100: 4px across, 2px down");
    assert.deepEqual((await row("one-off")).map((p) => p.problem), ["radius-off-ladder"]);
    assert.deepEqual(await cornerProblems(page, "[data-testid='dot']"), [], "a small round-ended [data-shape]");
    assert.deepEqual((await row("gone")).map((p) => p.problem), ["missing"]);
  } finally {
    await browser.close();
  }
});

test("V5: a see-through token counts only at its own alpha; an opaque token at any", { timeout: 60_000 }, async () => {
  const { chromium } = createRequire(fileURLToPath(new URL("../../e2e/package.json", import.meta.url)))("@playwright/test");
  const channel = process.env.UI_AUDIT_CHANNEL;
  const browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });
  try {
    const page = await browser.newPage();
    await page.setContent(`<style>
        :root { --color-bg: #fcfcfd; --color-fg: #0f1115; --color-hover: rgb(15 20 30 / 0.04); --color-border-strong: #9da1aa; }
        body { margin: 0; background: var(--color-bg); color: var(--color-fg); }
        div { height: 10px; }
      </style>
      <main data-fixture-root>
        <div style="background: rgb(15 20 30 / 0.04)">hover</div>
        <div style="background: rgb(15 17 21 / 0.1)">ink at 10%</div>
        <div style="background: rgb(157 161 170)">strong line</div>
        <div style="background: rgb(15 20 30)">opaque hover</div>
        <div style="background: rgb(15 20 30 / 0.3)">hover darker</div>
      </main>`);
    const { invalidColor } = await inspectVisualInvariants(page);
    assert.deepEqual(invalidColor.map((e) => e.text), ["opaque hover", "hover darker"], JSON.stringify(invalidColor));
    // Dark: the see-through tokens are white, as gray as can be, and still only at their own alpha.
    await page.setContent(`<style>
        :root { --color-bg: #111114; --color-fg: #f5f5f6; --color-hover: rgb(255 255 255 / 0.045); --color-border: rgb(255 255 255 / 0.08); --color-dim: #5e6169; }
        body { margin: 0; background: var(--color-bg); color: var(--color-fg); }
        div { height: 10px; }
      </style>
      <main data-fixture-root>
        <div style="background: rgb(255 255 255 / 0.045)">hover</div>
        <div style="border-top: 1px solid rgb(255 255 255 / 0.08)">line</div>
        <div style="background: rgb(245 245 246 / 0.1)">ink at 10%</div>
        <div style="background: rgb(120 120 120)">a plain gray</div>
        <div style="background: rgb(255 255 255 / 0.6)">white at 60%</div>
        <div style="background: rgb(255 255 255)">white</div>
      </main>`);
    const dark = await inspectVisualInvariants(page);
    assert.deepEqual(dark.invalidColor.map((e) => e.text), ["white at 60%", "white"], JSON.stringify(dark.invalidColor));
  } finally {
    await browser.close();
  }
});
