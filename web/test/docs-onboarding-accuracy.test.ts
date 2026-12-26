// Guards user-facing installation and approval documentation against stale
// pinned release tags, shell comments that break interactive zsh paste, and
// missing instructions for disabling cross-session approvals.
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

test("install.md does not pin a hardcoded release tag or put # comments in the Hub-free install command", () => {
  const install = doc("install.md");
  const block = section(install, "### Install without trusting Droppen Hub", /\n##+ /);
  const codeMatch = block.match(/```sh\n([\s\S]*?)\n```/);
  assert.ok(codeMatch, "expected a sh code block");
  const snippet = codeMatch[1]!;

  assert.match(snippet, /^tag=<version>$/m, "use bare tag=<version> with no trailing comment (interactive zsh treats # as a command)");
  assert.doesNotMatch(snippet, /^tag=v\d+\.\d+\.\d+/m, "do not pin a concrete release tag readers might copy verbatim");
  assert.doesNotMatch(snippet, /#/, "copy-pasteable shell commands must not contain # comments");
  assert.ok(block.includes("https://github.com/getdroppen/droppen/releases"), "point readers to the releases page for the latest tag");
  assert.match(install, /--source-ref refs\/tags\/<version>/, "Verify a download keeps the same <version> placeholder");
});

test("quickstart.md documents how to turn off cross-session approvals in the approvals section", () => {
  const quickstart = doc("quickstart.md");
  const security = doc("security-model.md");
  const approvals = section(quickstart, "### What each agent asks you", /\n## /);

  assert.ok(approvals.includes("~/configurations/application.toml"), "name the config file path");
  assert.ok(approvals.includes("[agents]"), "name the [agents] table");
  assert.ok(approvals.includes('approvals = "off"'), "show quoted TOML setting");
  assert.match(approvals, /restart/i, "remind readers to restart Droppen");
  assert.ok(approvals.includes("v0.2.162"), "note the v0.2.162 version threshold");
  assert.ok(
    approvals.includes("security-model.md#sessions-that-approve-for-you"),
    "link to security-model.md for restart instructions and full details",
  );
  assert.match(security, /^## Sessions that approve for you$/m, "target heading exists in docs/security-model.md");
});
