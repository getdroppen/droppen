import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { runPool } from "../../scripts/ui-audit/lib/invariants.mjs";
import {
  formatAuditSummary,
  formatErrorReason,
  formatStepName,
  runAudit,
  VIEWPORTS,
} from "../../scripts/ui-audit/run.mjs";

function makeTempOut(t: test.TestContext): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "droppen-ui-audit-unit-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function makeFakeBrowser() {
  let openContexts = 0;
  let closedContexts = 0;
  return {
    get openContexts() {
      return openContexts;
    },
    get closedContexts() {
      return closedContexts;
    },
    async newContext() {
      openContexts += 1;
      return {
        async close() {
          closedContexts += 1;
        },
      };
    },
  };
}

test("synchronous throw in an audit step reports ERROR with step name and reason, never PASS", async (t) => {
  const out = makeTempOut(t);
  const browser = makeFakeBrowser();
  const stdout: string[] = [];
  const stderr: string[] = [];

  function auditBrokenSync() {
    throw new TypeError("Cannot read properties of null (reading 'getBoundingClientRect')");
  }

  const outcome = await runAudit({
    out,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: true,
    browser,
    fixtures: [{ name: "settings", run: auditBrokenSync }],
    log: (line: string) => stdout.push(line),
    errorLog: (line: string) => stderr.push(line),
  });

  const printed = stdout.join("\n");
  const errOut = stderr.join("\n");
  const report = fs.readFileSync(path.join(out, "report.txt"), "utf8");

  assert.equal(outcome.exitCode, 1);
  assert.equal(outcome.errors.length, 1);
  assert.equal(browser.closedContexts, 1);
  assert.doesNotMatch(printed, /\bPASS\b/);
  assert.doesNotMatch(report, /\bPASS\b/);
  assert.match(printed, /ui-audit: ERROR \(1 step crashed\)/);
  assert.match(printed, /settings \(auditBrokenSync\) \[light\/desktop\]: Cannot read properties of null/);
  assert.equal(report, `${printed}\n`);
  assert.match(errOut, /ERROR in settings \(auditBrokenSync\) \[light\/desktop\]/);
});

for (const check of [true, false]) {
  test(`async rejection reports ERROR (never PASS or report only) in ${check ? "--check" : "default"} mode`, async (t) => {
    const out = makeTempOut(t);
    const browser = makeFakeBrowser();
    const stdout: string[] = [];
    const stderr: string[] = [];

    async function auditAsyncBoom() {
      await Promise.resolve();
      throw new Error("locator.waitFor: Timeout 30000ms exceeded");
    }

    const outcome = await runAudit({
      out,
      themes: ["dark"],
      views: [VIEWPORTS.mobile],
      check,
      browser,
      fixtures: [{ name: "accounts", run: auditAsyncBoom }],
      log: (line: string) => stdout.push(line),
      errorLog: (line: string) => stderr.push(line),
    });

    const printed = stdout.join("\n");
    const report = fs.readFileSync(path.join(out, "report.txt"), "utf8");

    assert.equal(outcome.exitCode, 1);
    assert.equal(outcome.errors.length, 1);
    assert.doesNotMatch(printed, /\bPASS\b/);
    assert.doesNotMatch(printed, /report only/);
    assert.doesNotMatch(report, /\bPASS\b/);
    assert.match(report, /ui-audit: ERROR \(1 step crashed\)/);
    assert.match(report, /accounts \(auditAsyncBoom\) \[dark\/mobile\]: locator\.waitFor: Timeout 30000ms exceeded/);
  });
}

test("multiple concurrent and sequential step crashes are all reported without dropping errors", async (t) => {
  const out = makeTempOut(t);
  const browser = makeFakeBrowser();
  const stdout: string[] = [];
  const stderr: string[] = [];
  let healthyRuns = 0;

  async function auditFirstCrash(theme: string, view: { name: string }) {
    await new Promise((r) => setTimeout(r, theme === "light" ? 20 : 5));
    throw new Error(`first boom on ${theme}/${view.name}`);
  }

  function auditSecondCrash(theme: string, view: { name: string }) {
    if (theme === "dark" && view.name === "mobile") {
      throw new Error("second sync boom on dark/mobile");
    }
    healthyRuns += 1;
  }

  const outcome = await runAudit({
    out,
    themes: ["light", "dark"],
    views: [VIEWPORTS.desktop, VIEWPORTS.mobile],
    check: true,
    concurrency: 4,
    browser,
    fixtures: [
      { name: "cloud-bar", run: auditFirstCrash },
      { name: "quota", run: auditSecondCrash },
    ],
    log: (line: string) => stdout.push(line),
    errorLog: (line: string) => stderr.push(line),
  });

  const printed = stdout.join("\n");
  const report = fs.readFileSync(path.join(out, "report.txt"), "utf8");

  assert.equal(outcome.exitCode, 1);
  assert.equal(outcome.errors.length, 5);
  assert.equal(healthyRuns, 3);
  assert.equal(browser.openContexts, 4);
  assert.equal(browser.closedContexts, 4);
  assert.doesNotMatch(printed, /\bPASS\b/);
  assert.doesNotMatch(report, /\bPASS\b/);
  assert.match(report, /ui-audit: ERROR \(5 steps crashed\)/);
  assert.match(report, /cloud-bar \(auditFirstCrash\) \[light\/desktop\]: first boom on light\/desktop/);
  assert.match(report, /cloud-bar \(auditFirstCrash\) \[light\/mobile\]: first boom on light\/mobile/);
  assert.match(report, /cloud-bar \(auditFirstCrash\) \[dark\/desktop\]: first boom on dark\/desktop/);
  assert.match(report, /cloud-bar \(auditFirstCrash\) \[dark\/mobile\]: first boom on dark\/mobile/);
  assert.match(report, /quota \(auditSecondCrash\) \[dark\/mobile\]: second sync boom on dark\/mobile/);
});

test("combined step crash and invariant failure reports both and never prints PASS", async (t) => {
  const out = makeTempOut(t);
  const browser = makeFakeBrowser();
  const stdout: string[] = [];
  const failures: Array<{ id: string; theme: string; viewport: string; actual: unknown; expected: string }> = [];

  async function auditInvariantFail(theme: string, view: { name: string }) {
    failures.push({ id: "button.radius", theme, viewport: view.name, actual: "4px", expected: "0px" });
  }

  async function auditCrashingStep() {
    throw new Error("target closed unexpectedly");
  }

  const outcome = await runAudit({
    out,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: true,
    browser,
    failures,
    fixtures: [
      { name: "devices", run: auditInvariantFail },
      { name: "updates", run: auditCrashingStep },
    ],
    log: (line: string) => stdout.push(line),
    errorLog: () => {},
  });

  const printed = stdout.join("\n");
  assert.equal(outcome.exitCode, 1);
  assert.doesNotMatch(printed, /\bPASS\b/);
  assert.match(printed, /ui-audit: ERROR \(1 step crashed, 1 invariant failure\)/);
  assert.match(printed, /updates \(auditCrashingStep\) \[light\/desktop\]: target closed unexpectedly/);
  assert.match(printed, /✗ button\.radius \[light\/desktop\] actual="4px" expected=0px/);
});

test("live URL mode captures crashes per viewport and never prints PASS", async (t) => {
  const out = makeTempOut(t);
  const stdout: string[] = [];

  const outcome = await runAudit({
    out,
    themes: ["light"],
    views: [VIEWPORTS.desktop, VIEWPORTS.mobile],
    liveUrl: "http://127.0.0.1:1/",
    check: true,
    auditLive: async (view: { name: string }) => {
      throw new Error(`page.goto: net::ERR_CONNECTION_REFUSED (${view.name})\nCall log:\n  - navigating`);
    },
    log: (line: string) => stdout.push(line),
    errorLog: () => {},
  });

  const printed = stdout.join("\n");
  assert.equal(outcome.exitCode, 1);
  assert.equal(outcome.errors.length, 2);
  assert.doesNotMatch(printed, /\bPASS\b/);
  assert.match(printed, /ui-audit: ERROR \(2 steps crashed\)/);
  assert.match(printed, /live \(auditLive\) \[desktop\]: page\.goto: net::ERR_CONNECTION_REFUSED \(desktop\)/);
  assert.match(printed, /live \(auditLive\) \[mobile\]: page\.goto: net::ERR_CONNECTION_REFUSED \(mobile\)/);
});

test("browser.newContext failure and non-Error throws are reported cleanly", async (t) => {
  const out = makeTempOut(t);
  const stdout: string[] = [];

  const outcome = await runAudit({
    out,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: true,
    browser: {
      async newContext() {
        throw "browser disconnected";
      },
    },
    fixtures: [{ name: "settings", run: async () => {} }],
    log: (line: string) => stdout.push(line),
    errorLog: () => {},
  });

  const printed = stdout.join("\n");
  assert.equal(outcome.exitCode, 1);
  assert.doesNotMatch(printed, /\bPASS\b/);
  assert.match(printed, /browser\.newContext \[light\/desktop\]: browser disconnected/);
});

test("healthy runs preserve exact PASS, FAIL, and report-only output and exit codes", async (t) => {
  const outPass = makeTempOut(t);
  const passLines: string[] = [];
  const passOutcome = await runAudit({
    out: outPass,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: true,
    browser: makeFakeBrowser(),
    fixtures: [{ name: "settings", run: async () => {} }],
    log: (line: string) => passLines.push(line),
    errorLog: () => {},
  });
  assert.equal(passOutcome.exitCode, 0);
  assert.equal(passLines.join("\n"), `ui-audit: PASS (all target invariants)\nui-audit: ${outPass}`);

  const outFail = makeTempOut(t);
  const failLines: string[] = [];
  const failOutcome = await runAudit({
    out: outFail,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: true,
    browser: makeFakeBrowser(),
    failures: [{ id: "row.height", theme: "light", viewport: "desktop", actual: 30, expected: "32px" }],
    fixtures: [{ name: "settings", run: async () => {} }],
    log: (line: string) => failLines.push(line),
    errorLog: () => {},
  });
  assert.equal(failOutcome.exitCode, 1);
  assert.equal(
    failLines.join("\n"),
    `ui-audit: FAIL (1)\n  ✗ row.height [light/desktop] actual=30 expected=32px\nui-audit: ${outFail}`,
  );

  const outReport = makeTempOut(t);
  const reportLines: string[] = [];
  const reportOutcome = await runAudit({
    out: outReport,
    themes: ["light"],
    views: [VIEWPORTS.desktop],
    check: false,
    browser: makeFakeBrowser(),
    fixtures: [{ name: "settings", run: async () => {} }],
    log: (line: string) => reportLines.push(line),
    errorLog: () => {},
  });
  assert.equal(reportOutcome.exitCode, 0);
  assert.equal(reportLines.join("\n"), `ui-audit: report only (pass --check to gate)\nui-audit: ${outReport}`);
});

test("runPool waits for every worker to settle and surfaces all concurrent errors", async () => {
  let slowerTaskFinished = false;
  let caught: unknown = null;

  try {
    await runPool(
      [
        async () => {
          throw new Error("fast crash");
        },
        async () => {
          await new Promise((r) => setTimeout(r, 30));
          slowerTaskFinished = true;
          throw new Error("slow crash");
        },
      ],
      2,
    );
  } catch (err) {
    caught = err;
  }

  assert.equal(slowerTaskFinished, true, "runPool must wait for in-flight workers before rejecting");
  assert.ok(caught instanceof AggregateError, "multiple worker failures must throw AggregateError");
  assert.equal(caught.errors.length, 2);
  assert.deepEqual(
    caught.errors.map((e: Error) => e.message).sort(),
    ["fast crash", "slow crash"],
  );
});

test("formatting helpers handle anonymous fixtures and unusual thrown values", () => {
  assert.equal(formatStepName({ name: "settings", run: () => {} }), "settings");
  assert.equal(formatStepName({ name: "cloud-bar", run: function auditCatchUp() {} }), "cloud-bar (auditCatchUp)");
  assert.equal(formatErrorReason(new Error("first line\nsecond line")), "first line");
  assert.equal(formatErrorReason(new RangeError("")), "RangeError");
  assert.equal(formatErrorReason({ code: 500 }), '{"code":500}');
  assert.deepEqual(
    formatAuditSummary({ check: true, failures: [], errors: [], out: "/tmp/out" }),
    ["ui-audit: PASS (all target invariants)", "ui-audit: /tmp/out"],
  );
});
