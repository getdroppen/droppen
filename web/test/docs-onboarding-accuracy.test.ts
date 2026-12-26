// Guards user-facing installation and approval documentation against stale
// pinned release tags and missing instructions for disabling cross-session
// approvals.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const doc = (name: string) => readFileSync(new URL(`../../docs/${name}`, import.meta.url), "utf8");

function section(markdown: string, heading: string, nextHeading: RegExp): string {
  const start = markdown.indexOf(heading);
  assert.notEqual(start, -1, `missing heading ${heading}`);
  const afterHeading = start + heading.length;
  const rest = markdown.slice(afterHeading);
  const next = rest.search(nextHeading);
  return next === -1 ? rest : rest.slice(0, next);
}

test("install.md does not pin a hardcoded release tag in Install without trusting Droppen Hub", () => {
  const install = doc("install.md");
  const block = section(install, "### Install without trusting Droppen Hub", /\n##+ /);

  assert.match(block, /^tag=<version>(?:\s|$)/m, "use the <version> placeholder matching Verify a download");
  assert.doesNotMatch(block, /^tag=v\d+\.\d+\.\d+/m, "do not pin a concrete release tag readers might copy verbatim");
  assert.ok(block.includes("https://github.com/getdroppen/droppen/releases"), "point readers to the releases page for the latest tag");
  assert.match(install, /--source-ref refs\/tags\/<version>/, "Verify a download keeps the same <version> placeholder");
});

test("quickstart.md documents cross-session approvals and how to turn them off in the approvals section", () => {
  const quickstart = doc("quickstart.md");
  const security = doc("security-model.md");
  const approvals = section(quickstart, "### What each agent asks you", /\n## /);

  assert.match(approvals, /another session on the same computer/i, "explain default cross-session approvals");
  assert.ok(approvals.includes("~/configurations/application.toml"), "name the config file path");
  assert.ok(approvals.includes("[agents]"), "name the [agents] table");
  assert.ok(approvals.includes('approvals = "off"'), "show quoted TOML setting");
  assert.match(approvals, /restart Droppen/i, "remind readers to restart Droppen");
  assert.match(approvals, /newer than v0\.2\.162/, "state the version requirement");
  assert.ok(
    approvals.includes("security-model.md#sessions-that-approve-for-you"),
    "link to security-model.md for restart instructions and full details",
  );
  assert.match(security, /^## Sessions that approve for you$/m, "target heading exists in docs/security-model.md");
});
