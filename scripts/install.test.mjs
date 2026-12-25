// Tests for scripts/install.sh's download checks and scripts/install-key.sh:
// `node --test scripts/install.test.mjs`. Needs sh, curl, tar and openssl.
//
// install.sh is read as a library (its last line, `main "$@"`, left out) and
// its download step is run against a release served from 127.0.0.1 by this
// file: the checksums, their signature (by a key made here, pinned into a
// copy of the script), and a tarball whose `droppen` only prints a version.
// Nothing is installed: the step stops at the staged binary, under a
// throwaway HOME.

import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, beforeEach, describe, test } from "node:test";
import { fileURLToPath } from "node:url";

const INSTALL = fileURLToPath(new URL("./install.sh", import.meta.url));
const INSTALL_KEY = fileURLToPath(new URL("./install-key.sh", import.meta.url));
const VERSION = "v9.9.9";
const TARBALL = `droppen-${VERSION}-linux-x86_64.tar.gz`;
const sha256 = (data) => createHash("sha256").update(data).digest("hex");

const keyPair = () => generateKeyPairSync("ec", { namedCurve: "prime256v1" });
const pem = (publicKey) => publicKey.export({ type: "spki", format: "pem" }).trimEnd();

let root, server, base, files, release;

/** install.sh as a library, with `key` (a PEM, or "") as its SUMS_KEY. */
function library(key) {
  const text = readFileSync(INSTALL, "utf8");
  const lines = text.trimEnd().split("\n");
  assert.equal(lines.at(-1), 'main "$@"', "install.sh ends by running main");
  let body = `${lines.slice(0, -1).join("\n")}\n`;
  // The key install.sh pins (or ''), single-quoted: replaced by this one.
  const pinned = /\nSUMS_KEY='[^']*'\n/g;
  assert.equal(body.match(pinned)?.length, 1, "install.sh sets SUMS_KEY once");
  body = body.replace(pinned, `\nSUMS_KEY='${key}'\n`);
  const file = join(root, `install-${Math.random().toString(36).slice(2)}.sh`);
  writeFileSync(file, body);
  return file;
}

/** Runs install.sh's download step; `{code, stdout, stderr}`. */
function download(lib, env = {}) {
  const home = join(root, "home");
  const script = `. "$1"; set_paths; OS=linux; ARCH=x86_64; VERSION=${VERSION}; TMP=$(mktemp -d "$HOME/t.XXXXXX"); check_base; download_and_verify; echo "installed: $NEW_VERSION"`;
  return new Promise((resolve) => {
    execFile("sh", ["-c", script, "sh", lib], {
      env: { PATH: process.env.PATH, HOME: home, DROPPEN_RELEASE_BASE: base, ...env },
    }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
  });
}

/** Whether download_and_verify left any staged binary or directory behind. */
const hasStaged = () => {
  const binDir = join(root, "home", ".local/share/remote-hand/bin");
  if (!existsSync(binDir)) return false;
  return readdirSync(binDir).some((name) => name.startsWith(".installer-new"));
};

test("service logs live under Droppen's folder, and an old install's logs are copied over, never moved", async () => {
  const lib = library("");
  const home = join(root, "logs-home");
  const oldDir = join(home, "Library/Logs/remote-hand");
  const logDir = join(home, "Library/Logs/Droppen/server");
  const script = `. "$1"; INSTANCE=default; OS=macos; log_dirs; printf 'dirs %s|%s\\n' "$LOG_DIR" "$OLD_LOG_DIR"; mkdir -p "$OLD_LOG_DIR"; printf 'old\\n' >"$OLD_LOG_DIR/default.log"; printf 'olderr\\n' >"$OLD_LOG_DIR/default.err.log"; private_logs "$LOG_DIR/default.log" "$LOG_DIR/default.err.log"; printf 'new '; cat "$LOG_DIR/default.log"; printf 'err '; cat "$LOG_DIR/default.err.log"; printf 'old '; cat "$OLD_LOG_DIR/default.log"; printf 'note '; log_paths_note | tr '\\n' '~'; printf '\\n'; XDG_STATE_HOME="$HOME/xdg"; OS=linux; log_dirs; printf 'linux %s|%s\\n' "$LOG_DIR" "$OLD_LOG_DIR"`;
  const { code, stdout, stderr } = await new Promise((resolve) => {
    execFile("sh", ["-c", script, "sh", lib], { env: { PATH: process.env.PATH, HOME: home } }, (error, out, err) =>
      resolve({ code: error ? error.code : 0, stdout: out, stderr: err }),
    );
  });
  assert.equal(code, 0, stderr);
  const lines = stdout.trim().split("\n");
  assert.equal(lines[0], `dirs ${logDir}|${oldDir}`, "macOS: a server folder inside the desktop app's log folder");
  assert.equal(lines[1], "new old", "the old log is copied over");
  assert.equal(lines[2], "err olderr", "and its error log too");
  assert.equal(lines[3], "old old", "the old file stays where an older service may still write it");
  assert.equal(lines[4], `note ${logDir}~    ${oldDir} (logs from before this release)`, "uninstall names both folders");
  assert.equal(lines[5], `linux ${join(home, "xdg/droppen")}|${join(home, "xdg/remote-hand")}`, "Linux: under XDG_STATE_HOME");

  // A log this release already made is never overwritten by the old one.
  const freshHome = join(root, "logs-fresh-home");
  const keepScript = `. "$1"; INSTANCE=default; OS=macos; log_dirs; mkdir -p "$LOG_DIR" "$OLD_LOG_DIR"; printf 'new\\n' >"$LOG_DIR/default.log"; printf 'old\\n' >"$OLD_LOG_DIR/default.log"; private_logs "$LOG_DIR/default.log"; cat "$LOG_DIR/default.log"`;
  const kept = await new Promise((resolve) => {
    execFile("sh", ["-c", keepScript, "sh", lib], { env: { PATH: process.env.PATH, HOME: freshHome } }, (error, out, err) =>
      resolve({ code: error ? error.code : 0, stdout: out, stderr: err }),
    );
  });
  assert.equal(kept.code, 0, kept.stderr);
  assert.equal(kept.stdout, "new\n");
});
/** The release's files, served at /download/<version>/<name>. */
function publish(name, content) {
  writeFileSync(join(release, name), content);
}

function tarball() {
  const dir = join(root, "pkg");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "droppen"), "#!/bin/sh\necho 'droppen 9.9.9'\n");
  chmodSync(join(dir, "droppen"), 0o755);
  execFileSync("tar", ["-czf", join(release, TARBALL), "-C", dir, "droppen"]);
  return readFileSync(join(release, TARBALL));
}

/** A signed release: SHA256SUMS, SHA256SUMS-server and its signature by `privateKey`. */
function signedRelease(privateKey, { sums } = {}) {
  const bytes = tarball();
  const list = sums ?? `${sha256(bytes)}  ./${TARBALL}\n`;
  publish("SHA256SUMS", `${list}${"0".repeat(64)}  ./Droppen-9.9.9.dmg\n`);
  publish("SHA256SUMS-server", list);
  publish("SHA256SUMS-server.sig", sign("sha256", Buffer.from(list), privateKey));
}

before(async () => {
  root = mkdtempSync(join(tmpdir(), "install-test-"));
  files = join(root, "served");
  server = createServer((req, res) => {
    const path = join(files, decodeURIComponent(new URL(req.url, "http://x").pathname));
    if (!path.startsWith(files) || !existsSync(path)) {
      res.writeHead(404).end("not found");
      return;
    }
    res.writeHead(200).end(readFileSync(path));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  base = `http://127.0.0.1:${server.address().port}/releases`;
});

after(() => {
  server.close();
  rmSync(root, { recursive: true, force: true });
});

beforeEach(() => {
  rmSync(files, { recursive: true, force: true });
  rmSync(join(root, "home"), { recursive: true, force: true });
  release = join(files, "releases", "download", VERSION);
  mkdirSync(release, { recursive: true });
  mkdirSync(join(root, "home"));
});

describe("install.sh with no release key pinned", () => {
  test("goes by the release's SHA256SUMS, as before", async () => {
    signedRelease(keyPair().privateKey);
    const r = await download(library(""));
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /SHA-256 verified: [0-9a-f]{64} \(droppen-v9\.9\.9-linux-x86_64\.tar\.gz\)/);
    assert.doesNotMatch(r.stdout, /Signature verified/);
    assert.match(r.stdout, /installed: droppen 9\.9\.9/);
  });
});

describe("install.sh with a release key pinned", () => {
  const { publicKey, privateKey } = keyPair();

  test("checks SHA256SUMS-server's signature, then the tarball against it", async () => {
    signedRelease(privateKey);
    const r = await download(library(pem(publicKey)));
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /Signature verified: SHA256SUMS-server of v9\.9\.9/);
    assert.match(r.stdout, /SHA-256 verified/);
    assert.match(r.stdout, /installed: droppen 9\.9\.9/);
  });

  test("refuses checksums changed after they were signed", async () => {
    signedRelease(privateKey);
    publish("SHA256SUMS-server", `${"1".repeat(64)}  ./${TARBALL}\n`);
    const r = await download(library(pem(publicKey)));
    assert.equal(r.code, 1);
    assert.match(r.stderr, /does not check out with the release key/);
    assert.ok(!hasStaged(), "nothing staged");
  });

  test("refuses a signature by another key", async () => {
    signedRelease(keyPair().privateKey);
    const r = await download(library(pem(publicKey)));
    assert.equal(r.code, 1);
    assert.match(r.stderr, /does not check out with the release key/);
  });

  test("refuses a tarball the signed checksums do not list as it is", async () => {
    signedRelease(privateKey, { sums: `${"2".repeat(64)}  ./${TARBALL}\n` });
    const r = await download(library(pem(publicKey)));
    assert.equal(r.code, 1);
    assert.match(r.stdout, /Signature verified/);
    assert.match(r.stderr, /checksum mismatch for droppen-v9\.9\.9-linux-x86_64\.tar\.gz/);
    assert.ok(!hasStaged(), "nothing staged");
  });

  test("the latest release without a signature is refused, with no way around it offered", async () => {
    signedRelease(privateKey);
    rmSync(join(release, "SHA256SUMS-server.sig"));
    const refused = await download(library(pem(publicKey)));
    assert.equal(refused.code, 1);
    assert.match(refused.stderr, /the release v9\.9\.9 has no signature over its checksums/);
    assert.doesNotMatch(refused.stderr, /DROPPEN_ALLOW_UNSIGNED/);
    assert.ok(!hasStaged(), "nothing staged");
  });

  test("a release named with DROPPEN_VERSION without a signature is refused, unless DROPPEN_ALLOW_UNSIGNED=1", async () => {
    signedRelease(privateKey);
    rmSync(join(release, "SHA256SUMS-server.sig"));
    const refused = await download(library(pem(publicKey)), { DROPPEN_VERSION: VERSION });
    assert.equal(refused.code, 1);
    assert.match(refused.stderr, /published before they were signed has none/);
    assert.match(refused.stderr, /DROPPEN_ALLOW_UNSIGNED=1/);
    assert.ok(!hasStaged(), "nothing staged");

    const allowed = await download(library(pem(publicKey)), { DROPPEN_VERSION: VERSION, DROPPEN_ALLOW_UNSIGNED: "1" });
    assert.equal(allowed.code, 0, allowed.stderr);
    assert.match(allowed.stderr, /going by its SHA256SUMS alone/);
    assert.match(allowed.stdout, /installed: droppen 9\.9\.9/);
  });

  test("DROPPEN_ALLOW_UNSIGNED=1 never overrides a signature that does not check out", async () => {
    signedRelease(keyPair().privateKey);
    const r = await download(library(pem(publicKey)), { DROPPEN_ALLOW_UNSIGNED: "1" });
    assert.equal(r.code, 1);
    assert.match(r.stderr, /does not check out with the release key/);
  });
});

describe("where releases may come from", () => {
  const check = (where) =>
    new Promise((resolve) => {
      execFile("sh", ["-c", '. "$1"; check_base && echo ok', "sh", library("")], {
        env: { PATH: process.env.PATH, HOME: join(root, "home"), DROPPEN_RELEASE_BASE: where },
      }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
    });

  for (const where of [
    "https://github.com/getdroppen/droppen/releases",
    "https://mirror.example/droppen",
    "http://127.0.0.1:8000/releases",
    "http://localhost/releases",
    "http://[::1]:9000/releases",
  ]) {
    test(`takes ${where}`, async () => {
      const r = await check(where);
      assert.equal(r.code, 0, r.stderr);
    });
  }

  for (const where of [
    "http://github.com/getdroppen/droppen/releases",
    "http://127.0.0.1.example/releases",
    "http://127.0.0.1:80@mirror.example/releases",
    "http://localhost.example/releases",
    "https://user@mirror.example/releases",
    "ftp://mirror.example/releases",
    "github.com/getdroppen/droppen/releases",
  ]) {
    test(`refuses ${where}`, async () => {
      const r = await check(where);
      assert.equal(r.code, 1);
      assert.match(r.stderr, /DROPPEN_RELEASE_BASE must be an https:\/\/ address/);
    });
  }
});

describe("scripts/install-key.sh", () => {
  const keyOf = (file) => {
    try {
      return { code: 0, out: execFileSync(INSTALL_KEY, [file], { stdio: ["ignore", "pipe", "pipe"] }).toString() };
    } catch (error) {
      return { code: error.status, out: error.stdout.toString(), err: error.stderr.toString() };
    }
  };
  const withKey = (assignment) => {
    const file = join(root, `key-${Math.random().toString(36).slice(2)}.sh`);
    writeFileSync(file, `#!/bin/sh\n# SUMS_KEY= in a comment is not it\n${assignment}\necho rest\n`);
    return file;
  };

  test("this repository's install.sh: the key the script itself uses, or none", () => {
    library("");
    const assigned = execFileSync("sh", ["-c", '. "$1"; printf %s "$SUMS_KEY"', "sh", libraryOfRepo()]).toString();
    const r = keyOf(INSTALL);
    assert.equal(r.code, 0, r.err);
    assert.equal(r.out.trimEnd(), assigned);
  });

  test("prints a pinned key as install.sh reads it", () => {
    const key = pem(keyPair().publicKey);
    const file = library(key);
    assert.deepEqual(keyOf(file), { code: 0, out: `${key}\n` });
    const assigned = execFileSync("sh", ["-c", '. "$1"; printf %s "$SUMS_KEY"', "sh", file]).toString();
    assert.equal(assigned, key);
  });

  test("refuses a key written any other way", () => {
    const key = pem(keyPair().publicKey);
    for (const assignment of [
      `SUMS_KEY="${key}"`,
      `SUMS_KEY='${key.replaceAll("\n", " ")}'`,
      `SUMS_KEY='${key}'; SUMS_KEY=''`,
      `SUMS_KEY='${key.replace("-----END PUBLIC KEY-----", "")}'`,
      `SUMS_KEY='${key}'\nSUMS_KEY=''`,
      "SUMS_KEY=",
    ]) {
      assert.equal(keyOf(withKey(assignment)).code, 1, assignment);
    }
  });

  test("an installer from before the key has none", () => {
    assert.deepEqual(keyOf(withKey("# no key at all")), { code: 0, out: "" });
  });
});

/** The repository's install.sh as a library, unchanged. */
function libraryOfRepo() {
  const lines = readFileSync(INSTALL, "utf8").trimEnd().split("\n");
  const file = join(root, "install-repo.sh");
  writeFileSync(file, `${lines.slice(0, -1).join("\n")}\n`);
  return file;
}

describe("install.sh's summary", () => {
  // The aligned "  Label:     text" lines it ends with, as written in the script.
  const summary = () =>
    readFileSync(INSTALL, "utf8")
      .split("\n")
      .filter((line) => /^\s*say "  [A-Z][A-Za-z ]*:\s{2,}/.test(line));

  test("is in English, naming the buttons as the English interface names them", () => {
    const lines = summary();
    assert.ok(lines.length >= 10, "the summary lines are found");
    for (const line of lines) assert.doesNotMatch(line, /[　-鿿＀-￯]/, `a CJK word in an English line: ${line.trim()}`);
    const next = lines.filter((line) => line.includes("Next:"));
    assert.equal(next.length, 1);
    // As the shell prints it.
    const printed = execFileSync("sh", ["-c", `say() { printf '%s\\n' "$*"; }; ${next[0].trim()}`]).toString();
    assert.equal(printed, '  Next:       choose "Sign in to Droppen" on that page to add this device to your Droppen account\n');
  });
});

describe("install.sh enroll service halt and restart", () => {
  const runEnroll = ({ standing, code, running = true, enrollExit = 0, haltFails = false }) =>
    new Promise((resolve) => {
      const logFile = join(root, `enroll-events-${Math.random().toString(36).slice(2)}.log`);
      const script = `
. "$1"
INSTANCE=default
HUB=wss://hub.example
WHERE_CODES="my.droppen.app"
ENROLLED_NOW=""
HALTED=""
STAGED=""
CODE=$2
LOG=$3
TMP="$LOG.tmp"
STANDING=$4
RUNNING=$5
ENROLL_EXIT=$6
HALT_FAILS=$7
trap on_exit EXIT
agent_standing() { printf '%s\\n' "$STANDING"; }
service_running() { [ "$RUNNING" = "1" ]; }
service_halt() {
  if [ "$HALT_FAILS" = "1" ]; then
    echo "halt-die" >> "$LOG"
    die "could not stop droppen.service"
  fi
  echo "halt" >> "$LOG"
}
service_resume() { echo "resume" >> "$LOG"; }
nothing_changed() { printf 'Droppen was not started.'; }
run_bin() {
  echo "run_bin:$*" >> "$LOG"
  cat >/dev/null
  return "$ENROLL_EXIT"
}
enroll
echo "after:ENROLLED=$ENROLLED:ENROLLED_NOW=$ENROLLED_NOW:HALTED=$HALTED" >> "$LOG"
HALTED=""
`;
      execFile(
        "sh",
        [
          "-c",
          script,
          "sh",
          libraryOfRepo(),
          code,
          logFile,
          standing,
          running ? "1" : "0",
          String(enrollExit),
          haltFails ? "1" : "0",
        ],
        { env: { PATH: process.env.PATH, HOME: join(root, "home") } },
        (error, stdout, stderr) => {
          const events = existsSync(logFile) ? readFileSync(logFile, "utf8").trim().split("\n") : [];
          resolve({ code: error ? error.code : 0, stdout, stderr, events });
        },
      );
    });

  test("plain install or upgrade without a code never stops a running service", async () => {
    const r = await runEnroll({ standing: "not enrolled (a server on its own)", code: "", running: true });
    assert.equal(r.code, 0, r.stderr);
    assert.ok(!r.events.includes("halt"), `must not halt without code: ${r.events}`);
    assert.ok(!r.events.some((e) => e.startsWith("run_bin:")), `must not run enroll: ${r.events}`);
  });

  test("already enrolled instance with a code never stops a running service", async () => {
    const r = await runEnroll({ standing: "enrolled", code: "DR1-dummy", running: true });
    assert.equal(r.code, 0, r.stderr);
    assert.ok(!r.events.includes("halt"), `must not halt when already enrolled: ${r.events}`);
    assert.ok(!r.events.some((e) => e.startsWith("run_bin:")), `must not run enroll: ${r.events}`);
  });

  test("enrolling with a code stops a running server, announces it, and marks restart needed on success", async () => {
    const r = await runEnroll({ standing: "not enrolled (a server on its own)", code: "DR1-dummy", running: true, enrollExit: 0 });
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /Stopping the running server to enroll/);
    assert.equal(r.events[0], "halt");
    assert.match(r.events[1], /^run_bin:agent enroll - --hub wss:\/\/hub\.example --instance default$/);
    assert.ok(r.events.includes("after:ENROLLED=1:ENROLLED_NOW=1:HALTED=1"), `events: ${r.events}`);
  });

  test("a failed enroll restarts the halted service before exiting", async () => {
    const r = await runEnroll({ standing: "not enrolled (a server on its own)", code: "DR1-dummy", running: true, enrollExit: 1 });
    assert.equal(r.code, 1);
    assert.match(r.stdout, /Stopping the running server to enroll/);
    assert.equal(r.events[0], "halt");
    assert.match(r.events[1], /^run_bin:agent enroll -/);
    assert.equal(r.events[2], "resume", `must restart halted service on failure: ${r.events}`);
    assert.match(r.stderr, /Get a new code/);
  });

  test("if service_halt dies partway through, on_exit still restarts the service", async () => {
    const r = await runEnroll({
      standing: "not enrolled (a server on its own)",
      code: "DR1-dummy",
      running: true,
      haltFails: true,
    });
    assert.equal(r.code, 1);
    assert.match(r.stdout, /Stopping the running server to enroll/);
    assert.deepEqual(r.events, ["halt-die", "resume"], `on_exit must resume after failed halt: ${r.events}`);
  });

  test("lock refusal from another running server or app keeps the same code instead of asking for a new one", async () => {
    const r = await runEnroll({
      standing: "not enrolled (a server on its own)",
      code: "DR1-dummy",
      running: false,
      enrollExit: 75,
    });
    assert.equal(r.code, 1);
    assert.ok(!r.events.includes("halt"), `installer service was not running: ${r.events}`);
    assert.match(r.events[0], /^run_bin:agent enroll -/);
    assert.match(r.stderr, /Stop the other running server or app/);
    assert.match(r.stderr, /with the same code/);
    assert.doesNotMatch(r.stderr, /Get a new code/);
  });

  test("lock refusal after halting the installer service restarts it and keeps the same code", async () => {
    const r = await runEnroll({
      standing: "not enrolled (a server on its own)",
      code: "DR1-dummy",
      running: true,
      enrollExit: 75,
    });
    assert.equal(r.code, 1);
    assert.equal(r.events[0], "halt");
    assert.match(r.events[1], /^run_bin:agent enroll -/);
    assert.equal(r.events[2], "resume", `must restart halted service on lock refusal: ${r.events}`);
    assert.match(r.stderr, /Stop the other running server or app/);
    assert.match(r.stderr, /with the same code/);
    assert.doesNotMatch(r.stderr, /Get a new code/);
  });
});

const CJK = /[\u3000-\u9fff\uff00-\uffef]/;

describe("install.sh locale output (LC_ALL / LC_MESSAGES / LANG)", () => {
  const runLocale = (env) =>
    execFileSync("sh", ["-c", '. "$1"; if is_zh_locale; then echo zh; else echo en; fi', "sh", libraryOfRepo()], {
      env: { PATH: process.env.PATH, HOME: join(root, "home"), ...env },
    })
      .toString()
      .trim();

  test("follows POSIX precedence: LC_ALL > LC_MESSAGES > LANG", () => {
    assert.equal(runLocale({}), "en");
    assert.equal(runLocale({ LANG: "C" }), "en");
    assert.equal(runLocale({ LANG: "en_US.UTF-8" }), "en");
    assert.equal(runLocale({ LANG: "ja_JP.UTF-8" }), "en");
    assert.equal(runLocale({ LANG: "zh_CN.UTF-8" }), "zh");
    assert.equal(runLocale({ LANG: "zh_TW.UTF-8" }), "zh");
    assert.equal(runLocale({ LANG: "zh_HK.UTF-8" }), "zh");
    assert.equal(runLocale({ LANG: "zh-Hans" }), "zh");
    assert.equal(runLocale({ LC_MESSAGES: "zh_CN.UTF-8", LANG: "en_US.UTF-8" }), "zh");
    assert.equal(runLocale({ LC_MESSAGES: "en_US.UTF-8", LANG: "zh_CN.UTF-8" }), "en");
    assert.equal(runLocale({ LC_ALL: "C", LC_MESSAGES: "zh_CN.UTF-8", LANG: "zh_CN.UTF-8" }), "en");
    assert.equal(runLocale({ LC_ALL: "zh_CN.UTF-8", LC_MESSAGES: "en_US.UTF-8", LANG: "en_US.UTF-8" }), "zh");
    assert.equal(runLocale({ LC_ALL: "", LC_MESSAGES: "zh_TW.UTF-8", LANG: "en_US.UTF-8" }), "zh");
  });

  test("every CJK line in install.sh is gated by say_zh or is_zh_locale", () => {
    const lines = readFileSync(INSTALL, "utf8").split("\n");
    const cjkLines = [];
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      if (/^\s*#/.test(line)) continue;
      if (CJK.test(line)) {
        cjkLines.push({ num: i + 1, line });
        const gated = /^\s*say_zh\s/.test(line) || (i > 0 && /is_zh_locale/.test(lines[i - 1]));
        assert.ok(gated, `line ${i + 1} has unguarded CJK: ${line.trim()}`);
      }
    }
    assert.equal(cjkLines.length, 8, "all 8 Chinese messages remain available for zh* locales");
  });

  test("refuse_conflict, enroll, and do_uninstall emit no Chinese under en_US.UTF-8 and keep Chinese under zh_CN.UTF-8", () => {
    const runSnippet = (snippet, env) =>
      execFileSync("sh", ["-c", snippet, "sh", libraryOfRepo()], {
        env: { PATH: process.env.PATH, HOME: join(root, "home"), ...env },
      }).toString();

    const conflictSnippet = '. "$1"; set_paths; OTHERS=""; CONFLICT="existing"; (refuse_conflict) || true';
    const enConflict = runSnippet(conflictSnippet, { LANG: "en_US.UTF-8" });
    const zhConflict = runSnippet(conflictSnippet, { LANG: "zh_CN.UTF-8" });
    assert.doesNotMatch(enConflict, CJK);
    assert.match(enConflict, /Found an existing install: existing\./);
    assert.match(zhConflict, /发现已有的安装，本脚本不会改动它。/);

    const enrollSnippet = `
      . "$1"
      INSTANCE=default; HUB=wss://hub.example; WHERE_CODES="my.droppen.app"
      CODE=DR1-test; ENROLLED_NOW=""; HALTED=""
      agent_standing() { echo "not enrolled"; }
      service_running() { return 1; }
      run_bin() { cat >/dev/null; return 0; }
      enroll
    `;
    const enEnroll = runSnippet(enrollSnippet, { LANG: "en_US.UTF-8" });
    const zhEnroll = runSnippet(enrollSnippet, { LANG: "zh_CN.UTF-8" });
    assert.doesNotMatch(enEnroll, CJK);
    assert.match(enEnroll, /Keep the my\.droppen\.app page/);
    assert.match(zhEnroll, /请保持显示该代码的 my\.droppen\.app 页面打开/);

    for (const [locale, expectZh] of [
      [{ LANG: "en_US.UTF-8" }, false],
      [{ LANG: "zh_CN.UTF-8" }, true],
    ]) {
      const h = mkdtempSync(join(root, "uninst-loc-"));
      const cfg = join(h, ".config/remote-hand");
      const binDir = join(h, ".local/share/remote-hand/bin");
      mkdirSync(cfg, { recursive: true });
      mkdirSync(binDir, { recursive: true });
      writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
      writeFileSync(join(cfg, "droppen-install.env"), "label=droppen\nservice=none\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n");
      const out = execFileSync(
        "sh",
        [
          "-c",
          '. "$1"; set_paths; OS=linux; USER_UNIT_DIR="$HOME/.config/systemd/user"; check_platform() { :; }; service_stop() { :; }; stop_instance_shims() { :; }; do_uninstall',
          "sh",
          libraryOfRepo(),
        ],
        { env: { PATH: process.env.PATH, HOME: h, ...locale } },
      ).toString();
      if (expectZh) {
        assert.match(out, /Droppen 已卸载；数据已保留，重新安装即可继续使用：/);
      } else {
        assert.doesNotMatch(out, CJK);
        assert.match(out, /Droppen is uninstalled\. Your data was kept/);
      }
    }
  });
});

describe("install.sh staged binary argv[0] and DROPPEN_RUN_AS", () => {
  test("stages the downloaded binary under basename droppen (not .installer-new) and cleans up on exit", async () => {
    const dir = join(root, "pkg-argv0");
    mkdirSync(dir, { recursive: true });
    writeFileSync(
      join(dir, "droppen"),
      "#!/bin/sh\nprintf 'argv0=%s run_as=%s\\n' \"$0\" \"${DROPPEN_RUN_AS:-}\"\n",
    );
    chmodSync(join(dir, "droppen"), 0o755);
    execFileSync("tar", ["-czf", join(release, TARBALL), "-C", dir, "droppen"]);
    const bytes = readFileSync(join(release, TARBALL));
    publish("SHA256SUMS", `${sha256(bytes)}  ./${TARBALL}\n`);

    const home = join(root, "home");
    const script = `
      . "$1"
      set_paths
      OS=linux; ARCH=x86_64; VERSION=${VERSION}
      TMP=$(mktemp -d "$HOME/t.XXXXXX")
      HALTED=""; STAGED=""
      trap on_exit EXIT
      check_base
      download_and_verify
      printf 'NEW=%s\\n' "$NEW"
      printf 'VER=%s\\n' "$NEW_VERSION"
      RUN_BIN=$NEW
      printf 'RUN=%s\\n' "$(run_bin --probe)"
    `;
    const r = await new Promise((resolve) => {
      execFile("sh", ["-c", script, "sh", library("")], {
        env: { PATH: process.env.PATH, HOME: home, DROPPEN_RELEASE_BASE: base },
      }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
    });
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /NEW=.*\/\.installer-new\.[^/]+\/droppen\n/);
    assert.match(r.stdout, /VER=argv0=.*\/droppen run_as=\n/);
    assert.match(r.stdout, /RUN=argv0=.*\/droppen run_as=droppen\n/);
    assert.ok(!hasStaged(), "on_exit removes the staging directory");
  });

  test("run_bin sets DROPPEN_RUN_AS=droppen even when invoking the installed remote-hand-server binary", async () => {
    const home = mkdtempSync(join(root, "run-bin-"));
    const binDir = join(home, ".local/share/remote-hand/bin");
    mkdirSync(binDir, { recursive: true });
    const bin = join(binDir, "remote-hand-server");
    writeFileSync(bin, '#!/bin/sh\nprintf "argv0=%s run_as=%s\\n" "$0" "${DROPPEN_RUN_AS:-}"\n');
    chmodSync(bin, 0o755);

    const out = execFileSync("sh", ["-c", '. "$1"; set_paths; run_bin', "sh", libraryOfRepo()], {
      env: { PATH: process.env.PATH, HOME: home },
    }).toString();
    assert.match(out, /argv0=.*\/remote-hand-server run_as=droppen\n/);
  });
});

describe("install.sh uninstall shim cleanup", () => {
  const isAlive = (pid) => {
    try {
      process.kill(pid, 0);
      const stat = execFileSync("ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).trim();
      return stat !== "" && !stat.startsWith("Z");
    } catch {
      return false;
    }
  };

  const spawnSleeper = (ignoreTerm = false) => {
    const cmd = ignoreTerm ? 'trap "" TERM; sleep 60' : "sleep 60";
    const child = spawn("/bin/sh", ["-c", cmd], { detached: true, stdio: "ignore" });
    return child;
  };

  const killGroup = (child) => {
    if (!child || !child.pid) return;
    try { process.kill(-child.pid, "SIGKILL"); } catch {}
    try { process.kill(child.pid, "SIGKILL"); } catch {}
  };

  test("service files keep KillMode=process (systemd) and AbandonProcessGroup (launchd)", () => {
    const src = readFileSync(INSTALL, "utf8");
    assert.match(src, /\nKillMode=process\n/);
    assert.match(src, /<key>AbandonProcessGroup<\/key>\s*<true\/>/);
  });

  test("stops confirmed pty-shim, session-shim, and children (including SIGTERM-ignoring) while leaving others untouched", async () => {
    const home = mkdtempSync(join(root, "shim home ")); // intentional spaces in HOME
    const dataDir = join(home, ".local/share/remote-hand");
    const binDir = join(dataDir, "bin");
    const cfgDir = join(home, ".config/remote-hand");
    mkdirSync(binDir, { recursive: true });
    mkdirSync(cfgDir, { recursive: true });
    const bin = join(binDir, "remote-hand-server");
    writeFileSync(bin, "#!/bin/sh\n");
    chmodSync(bin, 0o755);
    writeFileSync(join(cfgDir, "droppen-install.env"), "label=droppen\nservice=none\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n");

    const uid = process.getuid();
    const ourPty = spawnSleeper(false);
    const ourPtyChild = spawnSleeper(true); // simulates interactive login shell ignoring SIGTERM
    const ourSes = spawnSleeper(false);
    const ourSesChild = spawnSleeper(false);
    const otherInstance = spawnSleeper(false);
    const desktopApp = spawnSleeper(false);
    const otherUser = spawnSleeper(false);
    const unverifiedBin = spawnSleeper(false);
    const unverifiedTrunc = spawnSleeper(false);
    const unverifiedProcExe = spawnSleeper(false);
    const deletedUpgraded = spawnSleeper(false);

    try {
      const fakePs = [
        `${ourPty.pid} 1 ${uid} ${ourPty.pid} ${bin} pty-shim --socket /tmp/s1.sock --exit-file ${dataDir}/instances/default/pty-shims/t1.exit --cols 80 --rows 24 -- /bin/bash`,
        `${ourPtyChild.pid} ${ourPty.pid} ${uid} ${ourPtyChild.pid} -bash`,
        `${ourSes.pid} 1 ${uid} ${ourSes.pid} ${bin} session-shim --socket /tmp/s2.sock --stderr-file ${dataDir}/instances/default/session-shims/s1.stderr --exit-file ${dataDir}/instances/default/session-shims/s1.exit -- claude`,
        `${ourSesChild.pid} ${ourSes.pid} ${uid} ${ourSesChild.pid} claude --print`,
        `${deletedUpgraded.pid} 1 ${uid} ${deletedUpgraded.pid} ${bin} pty-shim --socket /tmp/s9.sock --exit-file ${dataDir}/instances/default/pty-shims/t9.exit -- /bin/sh`,
        `${otherInstance.pid} 1 ${uid} ${otherInstance.pid} ${bin} pty-shim --socket /tmp/s3.sock --exit-file ${dataDir}/instances/work/pty-shims/t2.exit -- /bin/bash`,
        `${desktopApp.pid} 1 ${uid} ${desktopApp.pid} /Applications/Droppen.app/Contents/MacOS/droppen-server pty-shim --socket /tmp/s4.sock --exit-file ${dataDir}/instances/droppen-app/pty-shims/t3.exit -- /bin/zsh`,
        `${otherUser.pid} 1 ${uid + 1} ${otherUser.pid} ${bin} pty-shim --socket /tmp/s5.sock --exit-file ${dataDir}/instances/default/pty-shims/t4.exit -- /bin/bash`,
        `${unverifiedBin.pid} 1 ${uid} ${unverifiedBin.pid} /opt/custom/droppen-server pty-shim --socket /tmp/s6.sock --exit-file ${dataDir}/instances/default/pty-shims/t5.exit -- /bin/bash`,
        `${unverifiedTrunc.pid} 1 ${uid} ${unverifiedTrunc.pid} ${bin} session-shim --socket /tmp/s7.sock`,
        `${unverifiedProcExe.pid} 1 ${uid} ${unverifiedProcExe.pid} ${bin} pty-shim --socket /tmp/s8.sock --exit-file ${dataDir}/instances/default/pty-shims/t6.exit -- /bin/bash`,
      ].join("\n");
      const psFile = join(root, "fake-ps.txt");
      writeFileSync(psFile, `${fakePs}\n`);

      const script = `
        . "$1"
        PS_FILE=$2
        set_paths
        OS=linux
        USER_UNIT_DIR="$HOME/.config/systemd/user"
        check_platform() { :; }
        service_stop() { :; }
        list_procs() { cat "$PS_FILE"; }
        proc_exe() {
          case "$1" in
            ${unverifiedProcExe.pid}) printf '%s\\n' "/usr/bin/droppen-server" ;;
            ${deletedUpgraded.pid}) printf '%s\\n' "$BIN (deleted)" ;;
            *) printf '%s\\n' "$BIN" ;;
          esac
        }
        do_uninstall
      `;
      const r = await new Promise((resolve) => {
        execFile("sh", ["-c", script, "sh", libraryOfRepo(), psFile], {
          env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" },
        }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
      });
      assert.equal(r.code, 0, r.stderr);
      assert.doesNotMatch(r.stdout, CJK);
      assert.match(r.stdout, /Stopping 2 terminals and 1 agent session from instance default\.\.\./);
      assert.match(r.stdout, /Stopped 2 terminals and 1 agent session from instance default/);

      assert.equal(isAlive(ourPty.pid), false, "our pty-shim stopped");
      assert.equal(isAlive(ourPtyChild.pid), false, "SIGTERM-ignoring pty-shim child escalated and stopped");
      assert.equal(isAlive(ourSes.pid), false, "our session-shim stopped");
      assert.equal(isAlive(ourSesChild.pid), false, "our session-shim child stopped");
      assert.equal(isAlive(deletedUpgraded.pid), false, "upgraded (deleted) exe shim stopped");

      assert.equal(isAlive(otherInstance.pid), true, "other instance shim untouched");
      assert.equal(isAlive(desktopApp.pid), true, "desktop app shim untouched");
      assert.equal(isAlive(otherUser.pid), true, "other user shim untouched");
      assert.equal(isAlive(unverifiedBin.pid), true, "different-binary shim untouched");
      assert.equal(isAlive(unverifiedTrunc.pid), true, "truncated-args shim untouched");
      assert.equal(isAlive(unverifiedProcExe.pid), true, "mismatched /proc/exe shim untouched");

      assert.match(r.stderr, new RegExp(`left unverified terminal process pid ${unverifiedBin.pid} running`));
      assert.match(r.stderr, new RegExp(`left unverified agent session process pid ${unverifiedTrunc.pid} running`));
      assert.match(r.stderr, new RegExp(`left unverified terminal process pid ${unverifiedProcExe.pid} running`));
      assert.doesNotMatch(r.stderr, new RegExp(`pid ${otherInstance.pid}\\b`));
      assert.doesNotMatch(r.stderr, new RegExp(`pid ${desktopApp.pid}\\b`));
      assert.doesNotMatch(r.stderr, new RegExp(`pid ${otherUser.pid}\\b`));
    } finally {
      for (const c of [
        ourPty, ourPtyChild, ourSes, ourSesChild, otherInstance, desktopApp,
        otherUser, unverifiedBin, unverifiedTrunc, unverifiedProcExe, deletedUpgraded,
      ]) {
        killGroup(c);
      }
    }
  });

  test("does not kill shims when another service conflicts on the binary, or when running inside an ancestor shim", async () => {
    const home = mkdtempSync(join(root, "shim-self-"));
    const dataDir = join(home, ".local/share/remote-hand");
    const binDir = join(dataDir, "bin");
    mkdirSync(binDir, { recursive: true });
    const bin = join(binDir, "remote-hand-server");
    writeFileSync(bin, "#!/bin/sh\n");
    chmodSync(bin, 0o755);

    const uid = process.getuid();
    const conflictShim = spawnSleeper(false);
    try {
      // 1. Conflict case: leaves shim running with warning
      const rConflict = await new Promise((resolve) => {
        const script = `
          . "$1"
          set_paths
          OS=macos
          CONFLICT="another unit runs $BIN"
          list_procs() {
            printf '%s 1 %s %s %s pty-shim --socket /tmp/c.sock --exit-file %s/instances/default/pty-shims/c.exit -- /bin/sh\\n' \
              "${conflictShim.pid}" "${uid}" "${conflictShim.pid}" "$BIN" "$DATA_DIR"
          }
          stop_instance_shims
        `;
        execFile("sh", ["-c", script, "sh", libraryOfRepo()], {
          env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" },
        }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
      });
      assert.equal(rConflict.code, 0, rConflict.stderr);
      assert.equal(isAlive(conflictShim.pid), true, "conflict shim must not be killed");
      assert.match(rConflict.stderr, /another service also uses/);

      // 2. Ancestor self-protection: uninstall running inside a pty-shim leaves it alive and warns
      const rSelf = await new Promise((resolve) => {
        const script = `
          . "$1"
          set_paths
          OS=macos
          CONFLICT=""
          list_procs() {
            my_ppid=$(ps -o ppid= -p "$$" | tr -dc '0-9')
            printf '%s 1 %s %s %s pty-shim --socket /tmp/self.sock --exit-file %s/instances/default/pty-shims/self.exit -- /bin/sh\\n' \
              "$my_ppid" "${uid}" "$my_ppid" "$BIN" "$DATA_DIR"
            printf '%s %s %s %s sh -c uninstall\\n' "$$" "$my_ppid" "${uid}" "$$"
          }
          stop_instance_shims
        `;
        execFile("sh", ["-c", script, "sh", libraryOfRepo()], {
          env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" },
        }, (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }));
      });
      assert.equal(rSelf.code, 0, rSelf.stderr);
      assert.match(rSelf.stderr, /this uninstall is running inside it/);
    } finally {
      killGroup(conflictShim);
    }
  });
});

describe("install.sh POSIX shell compatibility", () => {
  const shells = ["sh", "bash", "dash"].filter((name) => {
    try {
      execFileSync("sh", ["-c", `command -v ${name} >/dev/null 2>&1`]);
      return true;
    } catch {
      return false;
    }
  });

  test("parses cleanly and runs locale and shim helpers under sh, bash, and dash", () => {
    assert.ok(shells.includes("sh"), "sh is available");
    for (const sh of shells) {
      execFileSync(sh, ["-n", INSTALL]);
      const out = execFileSync(
        sh,
        [
          "-c",
          '. "$1"; set_paths; printf "%s|%s|%s\\n" "$(is_zh_locale && echo zh || echo en)" "$(shim_count_label 1 2)" "$(shim_count_label 2 0)"',
          sh,
          libraryOfRepo(),
        ],
        { env: { PATH: process.env.PATH, HOME: join(root, "home"), LANG: "en_US.UTF-8" } },
      )
        .toString()
        .trim();
      assert.equal(out, "en|1 terminal and 2 agent sessions|2 terminals", sh);
    }
  });
});

const SYSTEMD_BIN = process.env.DROPPEN_SYSTEMD_TEST_BIN || "";

describe("install.sh real systemd end-to-end", { skip: !SYSTEMD_BIN || process.platform !== "linux" }, () => {
  test("installs under systemd --user, opens a real terminal, uninstalls cleanly with zero leftover shims and data kept", async () => {
    const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
    const ver = "v0.0.1";
    const tgz = `droppen-${ver}-linux-${arch}.tar.gz`;
    const pkgDir = mkdtempSync(join(root, "systemd-pkg-"));
    const relDir = join(files, "releases", "download", ver);
    mkdirSync(relDir, { recursive: true });
    writeFileSync(join(pkgDir, "droppen"), readFileSync(SYSTEMD_BIN));
    chmodSync(join(pkgDir, "droppen"), 0o755);
    execFileSync("tar", ["-czf", join(relDir, tgz), "-C", pkgDir, "droppen"]);
    const bytes = readFileSync(join(relDir, tgz));
    writeFileSync(join(relDir, "SHA256SUMS"), `${sha256(bytes)}  ./${tgz}\n`);

    const home = process.env.HOME;
    const label = "droppen-ci-smoke";
    const dataDir = join(home, ".local/share/remote-hand");
    const cfgDir = join(home, ".config/remote-hand");
    const bin = join(dataDir, "bin/remote-hand-server");
    const env = {
      ...process.env,
      LANG: "en_US.UTF-8",
      LC_ALL: "en_US.UTF-8",
      DROPPEN_RELEASE_BASE: base,
      DROPPEN_VERSION: ver,
      DROPPEN_ALLOW_UNSIGNED: "1",
      DROPPEN_NO_OPEN: "1",
      DROPPEN_LABEL: label,
      DROPPEN_PORT: "18741",
    };

    let sesShim = null;
    let otherShim = null;
    const findShims = (inst) => {
      const ps = execFileSync("ps", ["-ww", "-eo", "pid=,ppid=,args="], { encoding: "utf8" });
      return ps
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => (l.includes(" pty-shim ") || l.includes(" session-shim ")) && l.includes(`/instances/${inst}/`))
        .map((l) => Number(l.split(/\s+/)[0]));
    };

    try {
      const installRes = await new Promise((resolve) => {
        execFile("sh", [INSTALL], { env }, (error, stdout, stderr) =>
          resolve({ code: error ? error.code : 0, stdout, stderr }),
        );
      });
      assert.equal(installRes.code, 0, `${installRes.stdout}\n${installRes.stderr}`);
      assert.doesNotMatch(installRes.stdout, CJK, "no CJK in English install output");
      assert.match(installRes.stdout, /systemd user service droppen-ci-smoke\.service/);

      const active = execFileSync("systemctl", ["--user", "is-active", `${label}.service`], { env, encoding: "utf8" }).trim();
      assert.equal(active, "active");

      const pwFile = join(cfgDir, "initial-password");
      const pwText = readFileSync(pwFile, "utf8");
      const user = pwText.match(/^user:\s*(.+)$/m)?.[1]?.trim();
      const password = pwText.match(/^password:\s*(.+)$/m)?.[1]?.trim();
      assert.ok(user && password, `initial-password missing credentials:\n${pwText}`);

      const loginResp = await fetch("http://127.0.0.1:18741/api/auth/login", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ username: user, password }),
      });
      const loginText = await loginResp.text();
      assert.equal(loginResp.status, 200, loginText);
      const { token } = JSON.parse(loginText);
      assert.ok(token, "login returned bearer token");

      const termResp = await fetch("http://127.0.0.1:18741/api/terminals", {
        method: "POST",
        headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
        body: JSON.stringify({}),
      });
      const termText = await termResp.text();
      assert.equal(termResp.status, 200, termText);

      // Spawn a real session-shim for default and a real pty-shim for another instance.
      const sesDir = join(dataDir, "instances/default/session-shims");
      const otherDir = join(dataDir, "instances/other-ci/pty-shims");
      mkdirSync(sesDir, { recursive: true });
      mkdirSync(otherDir, { recursive: true });
      sesShim = spawn(
        bin,
        [
          "session-shim",
          "--socket", join(root, "ci-ses.sock"),
          "--stderr-file", join(sesDir, "s1.stderr"),
          "--exit-file", join(sesDir, "s1.exit"),
          "--", "/bin/sh", "-c", "sleep 120",
        ],
        { detached: true, stdio: "ignore" },
      );
      otherShim = spawn(
        bin,
        [
          "pty-shim",
          "--socket", join(root, "ci-other.sock"),
          "--exit-file", join(otherDir, "o1.exit"),
          "--", "/bin/sh", "-c", "sleep 120",
        ],
        { detached: true, stdio: "ignore" },
      );
      await new Promise((r) => setTimeout(r, 400));

      const beforeDefault = findShims("default");
      const beforeOther = findShims("other-ci");
      assert.equal(beforeDefault.length, 2, `expected 1 pty-shim + 1 session-shim before uninstall: ${beforeDefault}`);
      assert.equal(beforeOther.length, 1, `expected 1 other-instance shim: ${beforeOther}`);
      const psBefore = execFileSync("ps", ["-ww", "-eo", "pid=,ppid="], { encoding: "utf8" });
      const defaultChildren = psBefore
        .split("\n")
        .map((l) => l.trim().split(/\s+/))
        .filter((a) => beforeDefault.includes(Number(a[1])))
        .map((a) => Number(a[0]));
      assert.ok(defaultChildren.length >= 2, `expected children for both shims before uninstall: ${defaultChildren}`);

      const uninstallRes = await new Promise((resolve) => {
        execFile("sh", [INSTALL, "--uninstall"], { env }, (error, stdout, stderr) =>
          resolve({ code: error ? error.code : 0, stdout, stderr }),
        );
      });
      assert.equal(uninstallRes.code, 0, `${uninstallRes.stdout}\n${uninstallRes.stderr}`);
      assert.doesNotMatch(uninstallRes.stdout, CJK, "no CJK in English uninstall output");
      assert.match(uninstallRes.stdout, /Stopping 1 terminal and 1 agent session from instance default\.\.\./);
      assert.match(uninstallRes.stdout, /Stopped 1 terminal and 1 agent session from instance default/);

      let stillActive = false;
      try {
        execFileSync("systemctl", ["--user", "is-active", "--quiet", `${label}.service`], { env });
        stillActive = true;
      } catch {}
      assert.equal(stillActive, false, "systemd user service is stopped");
      assert.ok(!existsSync(join(home, `.config/systemd/user/${label}.service`)), "unit file is removed");
      assert.equal(findShims("default").length, 0, "no leftover shims for uninstalled default instance");
      for (const cpid of defaultChildren) {
        let alive = false;
        try {
          process.kill(cpid, 0);
          const stat = execFileSync("ps", ["-o", "stat=", "-p", String(cpid)], { encoding: "utf8" }).trim();
          alive = stat !== "" && !stat.startsWith("Z");
        } catch {}
        assert.equal(alive, false, `shim child pid ${cpid} must not remain after uninstall`);
      }
      assert.equal(findShims("other-ci").length, 1, "other instance shim stays running");
      assert.ok(existsSync(join(dataDir, "instances/default")), "instance data is kept");
      assert.ok(existsSync(join(cfgDir, "droppen-install.env")), "install marker is kept");
      assert.ok(!existsSync(bin), "installed binary is removed");
    } finally {
      for (const p of [sesShim, otherShim]) {
        if (p?.pid) {
          try { process.kill(-p.pid, "SIGKILL"); } catch {}
          try { process.kill(p.pid, "SIGKILL"); } catch {}
        }
      }
      try { execFileSync("systemctl", ["--user", "disable", "--now", `${label}.service`], { env, stdio: "ignore" }); } catch {}
      rmSync(join(home, `.config/systemd/user/${label}.service`), { force: true });
      rmSync(dataDir, { recursive: true, force: true });
      rmSync(cfgDir, { recursive: true, force: true });
      rmSync(join(home, ".local/state/droppen"), { recursive: true, force: true });
    }
  });
});
