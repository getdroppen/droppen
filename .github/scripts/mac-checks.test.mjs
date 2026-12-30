// Tests for the checks a release runs on a Mac and for what stops it when one
// does not pass: mac-checks-verdict.sh, mac-checks.sh with stand-ins for a
// Mac's tools, and release.yml itself.
//
//   node --test .github/scripts/mac-checks.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "../..");
const TMP = mkdtempSync(join(tmpdir(), "mac-checks-test-"));
after(() => rmSync(TMP, { recursive: true, force: true }));

const CHECKS = ["web-reproducible", "install-launchd", "fs-guard"];
const results = (over = {}) => CHECKS.map((c) => `${c}=${over[c] ?? "success"}`).join(" ");

// --- the verdict ---------------------------------------------------------

let n = 0;
function verdict(args, env = {}, cwd = TMP) {
  const output = join(TMP, `output-${++n}`);
  const summary = join(TMP, `summary-${n}`);
  writeFileSync(output, "");
  writeFileSync(summary, "");
  const { PATH, HOME } = process.env;
  const run = spawnSync("bash", [join(HERE, "mac-checks-verdict.sh"), ...args], {
    encoding: "utf8",
    cwd,
    env: { PATH, HOME, RUNNER_OS: "Linux", GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary, ...env },
  });
  const again = readFileSync(output, "utf8").match(/^again=(.*)$/m)?.[1];
  return { code: run.status, out: run.stdout + run.stderr, again, summary: readFileSync(summary, "utf8") };
}

test("all three passed: the release goes on, on any attempt", () => {
  for (const [checked, attempt] of [["1", "1"], ["1", "2"], ["2", "2"]]) {
    const got = verdict(["first", results(), checked, attempt]);
    assert.equal(got.code, 0, got.out);
    assert.equal(got.again, undefined);
  }
});

test("a check that is anything but a success stops the release and is named", () => {
  for (const check of CHECKS) {
    for (const outcome of ["failure", "cancelled", "skipped", "", "Success", "success,"]) {
      const got = verdict(["first", results({ [check]: outcome }), "1", "1"]);
      assert.equal(got.code, 1, `${check}=${outcome}: ${got.out}`);
      assert.match(got.out, new RegExp(`^::error [^\\n]*did not pass on macOS: ${check}\\.`, "m"));
      assert.equal(got.again, undefined);
      assert.match(got.summary, new RegExp(`\\| \`${check}\` \\| ${outcome || "not run"} \\|`));
    }
  }
});

test("a check missing from the results, or no results at all, is not a pass", () => {
  for (const check of CHECKS) {
    const without = results().split(" ").filter((r) => !r.startsWith(check)).join(" ");
    assert.equal(verdict(["first", without, "1", "1"]).code, 1, check);
  }
  // No attempt recorded either: the first one's, so a failure and not a re-run.
  const nothing = verdict(["first", "", "", "1"]);
  assert.equal(nothing.code, 1);
  assert.match(nothing.out, /did not pass on macOS: web-reproducible install-launchd fs-guard\./);
  assert.equal(verdict(["first", "nonsense", "1", "1"]).code, 1);
});

test("nothing in the results is taken for a file's name", () => {
  const cwd = mkdtempSync(join(TMP, "files-"));
  for (const c of CHECKS) writeFileSync(join(cwd, `${c}=success`), "");
  assert.equal(verdict(["first", "*=success", "1", "1"], {}, cwd).code, 1);
  assert.equal(verdict(["again", "fs-guard", "*"], {}, cwd).code, 1);
});

test("a failure of an earlier attempt runs again what did not pass, and only that, on a Mac", () => {
  const mac = { RUNNER_OS: "macOS" };
  let got = verdict(["first", results({ "fs-guard": "failure" }), "1", "2"], mac);
  assert.equal(got.code, 0, got.out);
  assert.equal(got.again, "fs-guard");
  got = verdict(["first", results({ "web-reproducible": "skipped", "fs-guard": "failure" }), "1", "3"], mac);
  assert.equal(got.again, "web-reproducible fs-guard");
  // No results: all of them.
  assert.equal(verdict(["first", "", "", "2"], mac).again, CHECKS.join(" "));
  // Never as a pass somewhere that cannot run them.
  got = verdict(["first", results({ "fs-guard": "failure" }), "1", "2"]);
  assert.equal(got.code, 1);
  assert.equal(got.again, undefined);
});

test("what was run again has to pass, whatever the others are", () => {
  assert.equal(verdict(["again", "fs-guard", results({ "web-reproducible": "skipped" })]).code, 0);
  for (const outcome of ["failure", "skipped", "cancelled", ""]) {
    assert.equal(verdict(["again", "fs-guard", results({ "fs-guard": outcome })]).code, 1, outcome);
    assert.equal(verdict(["again", "web-reproducible fs-guard", results({ "fs-guard": outcome })]).code, 1, outcome);
  }
});

test("the verdict takes nothing else", () => {
  for (const args of [[], ["first", results()], ["first", results(), "1", ""], ["first", results(), "x", "1"], ["again", ""], ["again", "", results()], ["again", " ", results()], ["later", results(), "1", "1"]]) {
    assert.equal(verdict(args).code, 2, JSON.stringify(args));
  }
});

// --- the checks, off a Mac -----------------------------------------------

// A repository with what the script reads, and stand-ins for a Mac's tools:
// each logs its call, and fails when `broken` is in its arguments.
const repo = join(TMP, "repo");
const bin = join(TMP, "bin");
const NODE = "22.0.0";
for (const dir of [bin, join(repo, ".github/scripts"), join(repo, ".github/workflows"), join(repo, "scripts")]) mkdirSync(dir, { recursive: true });
for (const file of ["mac-checks.sh", "unpack-artifact.sh", "tar-guard.sh"]) {
  writeFileSync(join(repo, ".github/scripts", file), readFileSync(join(HERE, file)));
  chmodSync(join(repo, ".github/scripts", file), 0o755);
}
writeFileSync(join(repo, ".github/workflows/release.yml"), 'env:\n  RUST_TOOLCHAIN: "1.2.3"\n');
writeFileSync(join(repo, ".nvmrc"), `${NODE}\n`);
writeFileSync(join(repo, "package.json"), '{\n  "packageManager": "pnpm@9.9.9"\n}\n');
const git = (...args) => {
  const run = spawnSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", ...args], { cwd: repo, encoding: "utf8" });
  assert.equal(run.status, 0, run.stderr);
  return run.stdout.trim();
};
git("init", "-q", "-b", "main");
git("add", "-A");
git("commit", "-q", "-m", "a commit");

const stand = (name, body) => {
  writeFileSync(join(bin, name), `#!/bin/bash\necho "${name} $*" >>"$CALLS"\ncase " $* " in *"\${BROKEN:-nothing is broken}"*) exit 7 ;; esac\n${body}\n`);
  chmodSync(join(bin, name), 0o755);
};
stand("uname", 'echo "${UNAME:-Darwin}"');
stand("node", '[ "$1" != --version ] || echo "v${NODE_IS:-' + NODE + '}"');
stand("npm", ":");
stand("pnpm", ":");
stand("rustup", ":");
stand("launchctl", ":");
// cargo, with each crate's tests: those it is asked for by name, or its own.
// It passes whatever it finds, as cargo does: $NO_TESTS is a crate whose filter
// finds nothing, $MISSING a test that is not there.
stand("cargo", `case " $* " in
  *" build "*) exit 0 ;;
  *" droppen-acp "*) found="\${*##* -- }" ;;
  *" droppen-base "*) found="procs::tests::a_process_is_dated_by_the_wall_clock procs::tests::a_group_is_told_by_a_marker_its_members_were_started_with procs::tests::another" ;;
  *" droppen-drive "*) found="mcp::host::tests::the_next_start_stops_what_a_crash_left_and_nothing_else mcp::host::tests::another" ;;
esac
case " $* " in *" \${NO_TESTS:-none} "*) found="" ;; esac
for t in $found; do [ "$t" = "\${MISSING:-}" ] || echo "test $t ... ok"; done
echo "test result: ok."`);

const artifacts = join(TMP, "artifacts");
mkdirSync(join(artifacts, "dist"), { recursive: true });
mkdirSync(join(artifacts, "aarch64-apple-darwin"), { recursive: true });
writeFileSync(join(artifacts, "dist/index.html"), "<title>web</title>");
writeFileSync(join(artifacts, "aarch64-apple-darwin/droppen-server"), "a server");
function tar(name, member) {
  const file = join(artifacts, name);
  const run = spawnSync("tar", ["-cf", file, "-C", artifacts, member], { encoding: "utf8", env: { ...process.env, COPYFILE_DISABLE: "1" } });
  assert.equal(run.status, 0, run.stderr);
  const sum = spawnSync("sh", ["-c", 'if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi', "sh", file], { encoding: "utf8" });
  return [file, sum.stdout.split(" ")[0]];
}
const web = tar("web-dist.tar", "dist");
const site = tar("web-site.tar", "dist");
const server = tar("server.tar", "aarch64-apple-darwin");
const WRONG = "0".repeat(64);

function check(args, env = {}) {
  const temp = mkdtempSync(join(TMP, "runner-"));
  const calls = join(temp, "calls");
  writeFileSync(calls, "");
  const run = spawnSync("bash", [join(repo, ".github/scripts/mac-checks.sh"), ...args], {
    encoding: "utf8",
    env: { PATH: `${bin}:${process.env.PATH}`, HOME: temp, RUNNER_TEMP: temp, CALLS: calls, GITHUB_ACTIONS: "true", ...env },
  });
  git("worktree", "prune");
  return { code: run.status, out: run.stdout + run.stderr, calls: readFileSync(calls, "utf8"), temp };
}
const ARGS = {
  "web-reproducible": ["web-reproducible", ...web, ...site],
  "install-launchd": ["install-launchd", ...server],
  "fs-guard": ["fs-guard"],
};

test("each check passes, on a checkout of its own, and says so", () => {
  for (const name of CHECKS) {
    const got = check(ARGS[name]);
    assert.equal(got.code, 0, `${name}: ${got.out}`);
    assert.match(got.out, new RegExp(`^${name} passed on macOS$`, "m"));
    assert.doesNotMatch(got.out, /::error/);
    assert.ok(existsSync(join(got.temp, "mac-checks/src/.nvmrc")), name);
    assert.equal(git("status", "--porcelain"), "", `${name} leaves the caller's checkout alone`);
  }
});

test("the web check compares both builds with the Linux ones, on the pinned pnpm", () => {
  const { calls } = check(ARGS["web-reproducible"]);
  assert.match(calls, /^npm install .* pnpm@9\.9\.9$/m);
  assert.match(calls, /^pnpm --filter @droppen\/web build$/m);
  assert.match(calls, /^pnpm --filter @droppen\/web build --outDir .*mac-checks\/site$/m);
  assert.match(calls, /^node scripts\/web-manifest\.mjs web\/dist --site .*mac-checks\/site --check .*linux\/web-manifest\.json$/m);
});

test("the launchd check takes the server it is given, or builds a debug one", () => {
  assert.doesNotMatch(check(ARGS["install-launchd"]).calls, /^cargo/m);
  assert.match(check(["install-launchd"]).calls, /^cargo \+1\.2\.3 build --locked -p droppen-server$/m);
});

test("a failure names the check and what it was doing", () => {
  const cases = [
    ["web-reproducible", { BROKEN: "pnpm@" }, "installing pnpm 9\\.9\\.9 and the web app's packages"],
    ["web-reproducible", { BROKEN: "web build " }, "building the web app"],
    ["web-reproducible", { BROKEN: "--check" }, "comparing both builds with the Linux ones"],
    ["install-launchd", { BROKEN: "gui/" }, "looking for this account's launchd session"],
    ["install-launchd", { BROKEN: "--test" }, "installing, using and uninstalling the service"],
    ["fs-guard", { BROKEN: "toolchain" }, "installing Rust 1\\.2\\.3"],
    ["fs-guard", { BROKEN: "droppen-acp" }, "building and running the ACP file guard and transcript move tests"],
    ["fs-guard", { BROKEN: "droppen-base" }, "building and running the process handling's tests"],
    ["fs-guard", { BROKEN: "droppen-drive" }, "building and running the hosted MCP servers' process tests"],
  ];
  for (const [name, env, doing] of cases) {
    const got = check(ARGS[name], env);
    assert.notEqual(got.code, 0, `${name} ${JSON.stringify(env)}`);
    assert.match(got.out, new RegExp(`^::error [^\\n]*::${name} failed on macOS while ${doing} \\(exit \\d+\\)$`, "m"));
    assert.doesNotMatch(got.out, /passed on macOS/);
  }
});

test("a filter that finds no test is a failure, in each crate", () => {
  for (const crate of ["droppen-acp", "droppen-base", "droppen-drive"]) {
    const got = check(ARGS["fs-guard"], { NO_TESTS: crate });
    assert.notEqual(got.code, 0, crate);
    assert.match(got.out, new RegExp(` of ${crate} did not run and pass`));
  }
});

test("so is one test that is not there, of all it names", () => {
  const script = readFileSync(join(HERE, "mac-checks.sh"), "utf8");
  const named = [...script.matchAll(/^ {2}((?:\w+::)+tests::\w+)$/gm)].map((m) => m[1]);
  assert.equal(named.filter((t) => t.startsWith("client::fs_guard::")).length, 8);
  assert.equal(named.filter((t) => t.startsWith("store::tests::")).length, 8);
  assert.equal(named.length, 19);
  for (const missing of named) {
    const got = check(ARGS["fs-guard"], { MISSING: missing });
    assert.notEqual(got.code, 0, missing);
    assert.match(got.out, new RegExp(`${missing} of droppen-\\w+ did not run and pass`));
  }
  // Each is a test of that crate: a rename shows here before it does on a Mac.
  const files = {
    client: "crates/droppen-acp/src/client/fs_guard",
    store: "crates/droppen-acp/src/store",
    procs: "crates/droppen-base/src/procs",
    mcp: "crates/droppen-drive/src/mcp/host",
  };
  for (const name of named) {
    const at = join(ROOT, files[name.split("::")[0]]);
    const text = [`${at}.rs`, ...(existsSync(at) ? readdirSync(at, { recursive: true }).filter((f) => f.endsWith(".rs")).map((f) => join(at, f)) : [])].filter(existsSync).map((f) => readFileSync(f, "utf8")).join("\n");
    assert.match(text, new RegExp(`fn ${name.split("::").at(-1)}\\(`), name);
  }
});

test("a pnpm that is not pinned is a failure, not the newest one", () => {
  const file = join(repo, "package.json");
  const pinned = readFileSync(file, "utf8");
  for (const manager of ['{}', '{ "packageManager": "npm@10.0.0" }', '{ "packageManager": "pnpm@" }', '{ "packageManager": "pnpm@latest" }']) {
    writeFileSync(file, manager);
    git("commit", "-q", "-am", "another manager");
    const got = check(ARGS["web-reproducible"]);
    assert.notEqual(got.code, 0, manager);
    assert.doesNotMatch(got.calls, /^npm /m, manager);
  }
  writeFileSync(file, pinned);
  git("commit", "-q", "-am", "pinned again");
});

test("an artifact that is not the one its job made is refused", () => {
  assert.notEqual(check(["web-reproducible", web[0], WRONG, ...site]).code, 0);
  assert.notEqual(check(["web-reproducible", ...web, site[0], WRONG]).code, 0);
  assert.notEqual(check(["install-launchd", server[0], WRONG]).code, 0);
  assert.notEqual(check(["install-launchd", server[0], ""]).code, 0);
});

test("the wrong machine is refused", () => {
  for (const name of CHECKS) assert.notEqual(check(ARGS[name], { UNAME: "Linux" }).code, 0, name);
  assert.notEqual(check(ARGS["web-reproducible"], { NODE_IS: "20.0.0" }).code, 0);
  assert.notEqual(check(ARGS["install-launchd"], { NODE_IS: "20.0.0" }).code, 0);
  // It would install a service for whoever runs it.
  const got = check(ARGS["install-launchd"], { GITHUB_ACTIONS: "" });
  assert.notEqual(got.code, 0);
  assert.doesNotMatch(got.calls, /^(launchctl|node .*--test)/m);
});

test("the checks take nothing else", () => {
  for (const args of [[], ["everything"], ["fs-guard", "x"], ["web-reproducible"], ["web-reproducible", ...web], ["install-launchd", server[0]]]) {
    assert.equal(check(args).code, 2, JSON.stringify(args));
  }
});

// --- release.yml ---------------------------------------------------------

const RELEASE = readFileSync(join(ROOT, ".github/workflows/release.yml"), "utf8");

/** The jobs of a workflow by name, each as its own keys' text, comments left out. */
function jobsOf(yaml) {
  const jobs = {};
  let job, key;
  for (const line of yaml.slice(yaml.indexOf("\njobs:\n") + 7).split("\n")) {
    if (/^\s*(#|$)/.test(line)) continue;
    const name = line.match(/^ {2}([\w-]+):\s*$/);
    const at = line.match(/^ {4}([\w-]+):(.*)$/);
    if (name) jobs[(job = name[1])] = {};
    else if (at) jobs[job][(key = at[1])] = at[2].trim();
    else jobs[job][key] += `\n${line}`;
  }
  return jobs;
}

/** The parts of a condition that all have to hold: its top-level `&&`s. */
function required(condition) {
  const text = condition.replace(/^\s*>-/, "").replace(/\$\{\{|\}\}/g, " ").replace(/\s+/g, " ").trim();
  const parts = [];
  let depth = 0, from = 0;
  for (let i = 0; i < text.length; i++) {
    if (text[i] === "(") depth++;
    else if (text[i] === ")") depth--;
    else if (depth === 0 && text.startsWith("||", i)) return [];
    else if (depth === 0 && text.startsWith("&&", i)) { parts.push(text.slice(from, i).trim()); from = i + 2; }
  }
  return [...parts, text.slice(from).trim()];
}

/** The jobs with an environment (its secrets) that can start before the checks have passed. */
function unguarded(yaml) {
  const jobs = Object.entries(jobsOf(yaml)).filter(([, job]) => "environment" in job);
  assert.ok(jobs.length > 0, "no job has an environment");
  return jobs
    .filter(([, job]) => !(job.needs ?? "").split(/[[\],\s]+/).includes("mac-checks") || !required(job.if ?? "").includes("needs.mac-checks.result == 'success'"))
    .map(([name]) => name);
}

const change = (from, to) => {
  assert.equal(RELEASE.split(from).length, 2, `${from}: once in release.yml`);
  return RELEASE.replace(from, to);
};

test("no job reaches the release secrets before the checks have passed", () => {
  assert.deepEqual(unguarded(RELEASE), []);
});

test("... and this test sees it when one could", () => {
  const clause = "      && needs.mac-checks.result == 'success'\n";
  assert.deepEqual(unguarded(change("needs: [meta, mac-checks, stage,", "needs: [meta, stage,")), ["release"]);
  assert.deepEqual(unguarded(change(clause, "")), ["release"]);
  assert.deepEqual(unguarded(change(clause, "      && needs.mac-checks.result != 'failure'\n")), ["release"]);
  assert.deepEqual(unguarded(change(clause, "      && (needs.mac-checks.result == 'success' || true)\n")), ["release"]);
  assert.deepEqual(unguarded(change(clause, `${clause}      || github.ref == 'refs/heads/main'\n`)), ["release"]);
  assert.deepEqual(unguarded(`${RELEASE}\n  another:\n    needs: release\n    runs-on: ubuntu-latest\n    environment:\n      name: release\n`), ["another"]);
});

test("release.yml and the verdict name the same checks, and only their outcomes count", () => {
  const { "mac-build": build, "mac-checks": gate } = jobsOf(RELEASE);
  const passed = `'${results()}'`;
  assert.ok(gate["runs-on"].includes(`needs.mac-build.outputs.mac_checks == ${passed}`), "the job stays on Linux when all passed");
  assert.ok(gate["runs-on"].includes("(needs.mac-build.outputs.mac_checks_attempt || '1') == github.run_attempt"), "... and on the attempt that ran them");
  assert.match(build.outputs, /mac_checks: \$\{\{ matrix\.key == 'aarch64' && format\('web-reproducible=\{0\} install-launchd=\{1\} fs-guard=\{2\}', steps\.web-reproducible\.outcome, steps\.install-launchd\.outcome, steps\.fs-guard\.outcome\) \|\| '' \}\}/);
  assert.match(build.outputs, /mac_checks_attempt: \$\{\{ matrix\.key == 'aarch64' && github\.run_attempt \|\| '' \}\}/);
  assert.equal("if" in gate, false, "it runs whenever the builds are good");
  assert.equal("continue-on-error" in gate, false);
});

test("a release builds the web app with a pinned pnpm, or not at all", () => {
  const meta = jobsOf(RELEASE).meta.steps;
  const from = meta.indexOf("          pnpm=$(sed ");
  const script = `set -euo pipefail\n${meta.slice(from, meta.indexOf("\n          fi\n", from) + 13)}\necho "pnpm=$pnpm"\n`;
  const cwd = mkdtempSync(join(TMP, "meta-"));
  const run = (manager) => {
    writeFileSync(join(cwd, "package.json"), manager);
    return spawnSync("bash", ["-c", script], { cwd, encoding: "utf8" });
  };
  assert.equal(run('{ "packageManager": "pnpm@10.6.3" }').stdout, "pnpm=10.6.3\n");
  for (const manager of ["{}", '{ "packageManager": "pnpm@" }', '{ "packageManager": "pnpm@latest" }']) {
    const got = run(manager);
    assert.equal(got.status, 1, manager);
    assert.match(got.stdout, /^::error::package\.json's packageManager pins no pnpm version/);
  }
});

/** The steps of a job, each as its text. */
const steps = (job) => job.steps.split(/\n(?= {6}- )/).slice(1);

test("the checks come after the last thing mac-build makes, and cannot fail it", () => {
  const { "mac-build": build, "mac-checks": gate } = jobsOf(RELEASE);
  const all = steps(build);
  const first = all.findIndex((s) => s.includes("mac-checks.sh"));
  const checks = all.slice(first);
  assert.equal(checks.length, 3, "nothing follows the checks");
  checks.forEach((s, i) => {
    assert.ok(s.includes(`        id: ${CHECKS[i]}\n`) && s.includes(`run: .github/scripts/mac-checks.sh ${CHECKS[i]}`), CHECKS[i]);
    for (const line of ["        if: matrix.key == 'aarch64'\n", "        continue-on-error: true\n", "        timeout-minutes: "]) assert.ok(s.includes(line), `${CHECKS[i]}: ${line.trim()}`);
  });
  const made = all.map((s, i) => (/upload-artifact|GITHUB_OUTPUT/.test(s) ? i : -1));
  assert.ok(Math.max(...made) < first, "every upload and every sha256 is before them");
  // What only the checks need cannot fail the job either.
  for (const s of all.slice(Math.max(...made) + 1, first)) assert.ok(s.includes("        continue-on-error: true\n"), s);

  const again = steps(gate);
  assert.ok(again.every((s) => !s.includes("continue-on-error")));
  for (const name of CHECKS) assert.equal(again.filter((s) => s.includes(`mac-checks.sh ${name}`) && s.includes(`!cancelled() && contains(steps.verdict.outputs.again, '${name}')`)).length, 1, name);
  assert.ok(again.at(-1).includes("mac-checks-verdict.sh again") && again.at(-1).includes("!cancelled() && steps.verdict.outputs.again != ''"));
});

test("a release has two Mac builds and one signing job, and nothing else is on a Mac", () => {
  const macs = Object.entries(jobsOf(RELEASE)).filter(([, job]) => /macos/.test(job["runs-on"] ?? "")).map(([name]) => name);
  assert.deepEqual(macs, ["mac-build", "mac-checks", "release"]);
  assert.match(jobsOf(RELEASE)["mac-checks"]["runs-on"], /&& 'ubuntu-latest' \|\| 'macos-latest'/);
});
