// Tests for scripts/install.sh and scripts/install-key.sh:
// `node --test scripts/install.test.mjs`. Needs sh, curl, tar and openssl.
//
// Nothing is installed on the host: install.sh is read as a library (its last
// line, `main "$@"`, left out) and run under a throwaway HOME against a fake
// release on 127.0.0.1. Real-service install/uninstall smoke tests (which touch
// $HOME on ephemeral CI VMs) live in scripts/install-service.test.mjs.

import assert from "node:assert/strict";
import { execFile, execFileSync, spawn, spawnSync } from "node:child_process";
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

  test("re-running the one-time-code install command on an already-installed running Linux service enrolls and preserves existing data", async () => {
    for (const scope of ["systemd-user", "systemd-system"]) {
      const home = mkdtempSync(join(root, `rerun-enroll-${scope}-`));
      const dataDir = join(home, ".local/share/remote-hand");
      const configDir = join(home, ".config/remote-hand");
      const binDir = join(dataDir, "bin");
      const instDir = join(dataDir, "instances/default");
      mkdirSync(binDir, { recursive: true });
      mkdirSync(configDir, { recursive: true });
      mkdirSync(join(instDir, "sessions"), { recursive: true });
      const sentinel = join(instDir, "sessions/keep.jsonl");
      writeFileSync(sentinel, '{"id":"s-keep"}\n');
      const marker = join(configDir, "droppen-install.env");
      const label = scope === "systemd-system" ? "droppen-tester" : "droppen";
      writeFileSync(marker, `service=${scope}\nlabel=${label}\nport=8700\ninstance=default\n`);
      const bin = join(binDir, "remote-hand-server");
      writeFileSync(bin, "#!/bin/sh\necho 0.2.162\n");
      chmodSync(bin, 0o755);
      const shimBin = join(home, "shim-bin");
      mkdirSync(shimBin, { recursive: true });
      for (const tool of ["systemctl", "sudo"]) {
        const p = join(shimBin, tool);
        writeFileSync(p, "#!/bin/sh\nexit 0\n");
        chmodSync(p, 0o755);
      }
      const eventsFile = join(home, "events.log");

      const r = await new Promise((resolve) =>
        execFile(
          "sh",
          [
            "-c",
            `
            . "$1"
            set_paths
            OS=linux
            ME=tester
            USER_UNIT_DIR="$HOME/.config/systemd/user"
            SYSTEM=0
            CODE=DR1-AAAA-BBBB
            HUB=wss://api.droppen.app
            LOG="$2"
            RUNNING=1
            user_bus() { return 0; }
            service_running() { [ "$RUNNING" = "1" ]; }
            service_halt() { echo "halt:$SERVICE:$LABEL" >>"$LOG"; RUNNING=0; }
            service_resume() { echo "resume:$SERVICE:$LABEL" >>"$LOG"; RUNNING=1; }
            service_write() { echo "write:$SERVICE:$LABEL" >>"$LOG"; SERVICE_CHANGED=0; }
            service_start() { echo "start:$SERVICE:$LABEL:restart=$RESTART" >>"$LOG"; RUNNING=1; }
            run_bin() {
              echo "run_bin:$*" >>"$LOG"
              case "$1 $2" in
                "user list") printf 'NAME\\tCREATED\\nalex\\t2026-01-01\\n' ;;
                "agent status") printf 'instance default: not enrolled (a server on its own)\\n' ;;
                "agent enroll")
                  [ "$RUNNING" = "0" ] || { echo "lock held" >&2; return 75; }
                  read -r stdin_code
                  echo "stdin:$stdin_code" >>"$LOG"
                  return 0 ;;
              esac
            }
            choose_service
            ensure_account
            ENROLLED_NOW=""
            enroll
            RESTART=0
            if [ -n "$ENROLLED_NOW" ]; then RESTART=1; fi
            service_write
            service_start
            HALTED=""
          `,
            "sh",
            libraryOfRepo(),
            eventsFile,
          ],
          { env: { PATH: `${shimBin}:${process.env.PATH}`, HOME: home, LANG: "en_US.UTF-8" } },
          (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }),
        ),
      );

      assert.equal(r.code, 0, `${scope} failed: ${r.stderr}`);
      const events = readFileSync(eventsFile, "utf8").trim().split("\n");
      assert.ok(events.includes("run_bin:user list --instance default"), `${scope}: checked existing account`);
      assert.ok(!events.some((e) => e.startsWith("run_bin:user add")), `${scope}: must preserve existing account`);
      const haltIdx = events.indexOf(`halt:${scope}:${label}`);
      const enrollIdx = events.findIndex((e) => e.startsWith("run_bin:agent enroll -"));
      const startIdx = events.indexOf(`start:${scope}:${label}:restart=1`);
      assert.ok(haltIdx >= 0 && enrollIdx > haltIdx && startIdx > enrollIdx, `${scope} order: ${events}`);
      assert.ok(events.includes("stdin:DR1-AAAA-BBBB"), `${scope}: passed one-time code on stdin`);
      assert.equal(readFileSync(sentinel, "utf8"), '{"id":"s-keep"}\n', `${scope}: preserved existing instance data`);
      assert.match(r.stdout, /Sign in with your existing account: alex/);
      assert.match(r.stdout, /Stopping the running server to enroll/);
      assert.match(r.stdout, /Joined\. This device is now in your Droppen account\./);
    }
  });

  test("running with DROPPEN_CODE on a non-script installation refuses and changes nothing", async () => {
    for (const kind of ["app-data", "other-bin"]) {
      const home = mkdtempSync(join(root, `conflict-code-${kind}-`));
      const dataDir = join(home, ".local/share/remote-hand");
      const configDir = join(home, ".config/remote-hand");
      const instDir = join(dataDir, "instances/default");
      mkdirSync(join(instDir, "sessions"), { recursive: true });
      const sentinel = join(instDir, "sessions/keep.jsonl");
      writeFileSync(sentinel, '{"id":"keep-untouched"}\n');
      let customBin = null;
      if (kind === "other-bin") {
        mkdirSync(join(dataDir, "bin"), { recursive: true });
        customBin = join(dataDir, "bin/remote-hand-server");
        writeFileSync(customBin, "#!/bin/sh\necho custom-binary\n");
        chmodSync(customBin, 0o755);
      }

      const r = await new Promise((resolve) =>
        execFile(
          "sh",
          [
            "-c",
            `
              . "$1"
              set_paths
              OS=linux
              ME=tester
              USER_UNIT_DIR="$HOME/.config/systemd/user"
              SYSTEM=0
              CODE=DR1-AAAA-BBBB
              check_platform() { :; }
              resolve_version() { echo "MUST_NOT_DOWNLOAD" >&2; exit 99; }
              do_install
            `,
            "sh",
            libraryOfRepo(),
          ],
          {
            env: {
              PATH: process.env.PATH,
              HOME: home,
              LANG: "en_US.UTF-8",
            },
          },
          (error, stdout, stderr) => resolve({ code: error ? error.code : 0, stdout, stderr }),
        ),
      );

      assert.equal(r.code, 1, `${kind}: must refuse with exit 1`);
      assert.match(r.stdout, /Found an existing install:/, `${kind}: explains conflict`);
      assert.match(r.stdout, /Nothing was changed\./, `${kind}: states nothing changed`);
      assert.equal(readFileSync(sentinel, "utf8"), '{"id":"keep-untouched"}\n', `${kind}: existing data untouched`);
      assert.equal(existsSync(join(configDir, "droppen-install.env")), false, `${kind}: no installer marker created`);
      assert.equal(existsSync(join(instDir, "agent/state.json")), false, `${kind}: no enrollment state created`);
      if (customBin) {
        assert.equal(readFileSync(customBin, "utf8"), "#!/bin/sh\necho custom-binary\n", `${kind}: custom binary untouched`);
      }
    }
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
    assert.equal(cjkLines.length, 15, "all 15 Chinese messages remain available for zh* locales");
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
        proc_ppid_pgid() { awk -v p="$1" '$1 == p { print $2, $4; exit }' "$PS_FILE"; }
        proc_pgid() { awk -v p="$1" '$1 == p { print $4; exit }' "$PS_FILE"; }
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
      assert.match(rConflict.stderr, /another unit runs .*remote-hand-server/);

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

describe("install.sh uninstall hardening (PID reuse, best-effort uninstall, staging cleanup, help, special HOME)", () => {
  test("never signals a reused pid or group leader during TERM/KILL escalation, avoids double TERM on group members, and re-verifies identity after recording start time", () => {
    const work = mkdtempSync(join(root, "pid-reuse-"));
    const src = readFileSync(INSTALL, "utf8");
    const startIdx = src.indexOf("# Canonical directory path");
    const endIdx = src.indexOf("\ndo_uninstall()");
    assert.ok(startIdx >= 0 && endIdx > startIdx, "located uninstall helper section");
    const section = src
      .slice(startIdx, endIdx)
      .split("\n")
      .filter((line) => !/^\s*#/.test(line))
      .join("\n")
      .replace(/(^|[^A-Za-z0-9_-])(kill|ps|sleep) (["0-9-])/g, "$1fake_$2 $3");
    const codeOnly = section
      .split("\n")
      .filter((line) => !/^\s*(warn|say)\s+"/.test(line))
      .join("\n");
    assert.doesNotMatch(codeOnly, /(^|[^A-Za-z0-9_-])(kill|sleep) /, "no real kill/sleep remains in stubbed section");
    const libPath = join(work, "stub-lib.sh");
    writeFileSync(libPath, `${section}\n`);

    const runSim = (scenario, osName = "linux") => {
      const simDir = mkdtempSync(join(work, `run-${scenario}-${osName}-`));
      const logFile = join(simDir, "log");
      const tickFile = join(simDir, "tick");
      writeFileSync(logFile, "");
      writeFileSync(tickFile, "0\n");
      const uid = process.getuid();
      const script = `
        set -eu
        . "$1"
        W=$2; SC=$3; OS=$4; LOG=$W/log
        say() { printf '%s\\n' "$*"; }
        warn() { printf 'warning: %s\\n' "$*" >&2; }
        DATA_DIR=/home/u/.local/share/remote-hand
        BIN_DIR=$DATA_DIR/bin
        BIN_NAME=remote-hand-server
        CMD_NAME=droppen
        BIN=$BIN_DIR/$BIN_NAME
        CMD=$BIN_DIR/$CMD_NAME
        INSTANCE=default
        CONFLICT=""
        E=$DATA_DIR/instances/default
        proc_stat_file() { printf '%s/no-proc-%s' "$W" "$1"; }
        proc_exe() {
          w=$(who "$1")
          case "$w" in "" | *STRANGER*) return 1 ;; *) printf '%s\\n' "$BIN" ;; esac
        }
        list_procs() {
          echo "5000 1 ${uid} 5000 $BIN pty-shim --socket /tmp/a.sock --exit-file $E/pty-shims/a.exit -- /bin/bash"
          echo "5001 5000 ${uid} 5001 -bash"
          echo "5002 5001 ${uid} 5001 sleeper-in-group"
          echo "6000 1 ${uid} 6000 $BIN session-shim --socket /tmp/b.sock --stderr-file $E/session-shims/b.stderr --exit-file $E/session-shims/b.exit -- claude"
          echo "6001 6000 ${uid} 6001 claude"
          printf '' >"$W/snapshot"
        }
        who() {
          t=$(cat "$W/tick")
          if { [ "$SC" = early ] || [ "$SC" = early_group ]; } && [ -f "$W/snapshot" ]; then
            if [ "$1" = 5001 ] || [ "$1" = 5002 ] || { [ "$1" = 5000 ] && [ "$OS" = macos ]; }; then
              echo "Sat Dec 26 02:00:00 2026 STRANGER-$1"
              return 0
            fi
          fi
          taken=0
          if [ "$SC" = reuse ] && [ "$t" -ge 3 ]; then taken=1; fi
          case "$1" in
            5000) if [ ! -f "$W/t5000" ]; then echo "Fri Dec 25 01:00:00 2026"; elif [ "$taken" = 1 ]; then echo "Fri Dec 25 01:00:05 2026 STRANGER-vim"; fi ;;
            5001) if [ ! -f "$W/t5001" ]; then echo "Fri Dec 25 01:00:01 2026"; elif [ "$taken" = 1 ]; then echo "Fri Dec 25 01:00:06 2026 STRANGER-cargo"; fi ;;
            5002) if [ "$SC" = member_only ]; then [ -f "$W/k5002" ] || echo "Fri Dec 25 01:00:02 2026"; elif [ "$SC" = once ]; then [ -f "$W/t5002" ] || echo "Fri Dec 25 01:00:02 2026"; fi ;;
            6000) [ -f "$W/t6000" ] || echo "Fri Dec 25 01:00:03 2026" ;;
            6001) if [ "$SC" = stubborn_child ]; then echo "Fri Dec 25 01:00:04 2026"; elif [ "$SC" = once ]; then [ -f "$W/t6001" ] || echo "Fri Dec 25 01:00:04 2026"; else [ -f "$W/k6001" ] || echo "Fri Dec 25 01:00:04 2026"; fi ;;
          esac
        }
        fake_ps() {
          case "$2" in
            pgid=) echo 999 ;;
            stat=) [ -z "$(who "$4")" ] || echo S ;;
            lstart=)
              if [ "$SC" = unreadable ] && [ -f "$W/rec$4" ]; then return 1; fi
              w=$(who "$4")
              [ -z "$w" ] || { echo "$w"; printf '' >"$W/rec$4"; } ;;
            ppid=*|pgid=,ppid=*|args=)
              w=$(who "$4")
              case "$w" in
                "" | *STRANGER*)
                  if [ "$SC" = early_group ]; then
                    case "$2" in
                      ppid=*) echo "1 5001" ;;
                      pgid=*) echo "5001 1" ;;
                      *) echo "stranger" ;;
                    esac
                  else
                    echo "1 1 stranger"
                  fi ;;
                *)
                  case "$4" in
                    5000) [ "$2" = "args=" ] && echo "$BIN pty-shim --socket /tmp/a.sock --exit-file $E/pty-shims/a.exit -- /bin/bash" || { [ "$2" = "pgid=,ppid=" ] && echo "5000 1" || echo "1 5000"; } ;;
                    5001) [ "$2" = "args=" ] && echo "-bash" || { [ "$2" = "pgid=,ppid=" ] && echo "5001 5000" || echo "5000 5001"; } ;;
                    5002) [ "$2" = "args=" ] && echo "sleeper-in-group" || { [ "$2" = "pgid=,ppid=" ] && echo "5001 5001" || echo "5001 5001"; } ;;
                    6000) [ "$2" = "args=" ] && echo "$BIN session-shim --socket /tmp/b.sock --stderr-file $E/session-shims/b.stderr --exit-file $E/session-shims/b.exit -- claude" || { [ "$2" = "pgid=,ppid=" ] && echo "6000 1" || echo "1 6000"; } ;;
                    6001) [ "$2" = "args=" ] && echo "claude" || { [ "$2" = "pgid=,ppid=" ] && echo "6001 6000" || echo "6000 6001"; } ;;
                  esac ;;
              esac ;;
          esac
        }
        fake_sleep() { echo $(($(cat "$W/tick") + 1)) >"$W/tick"; }
        fake_kill() {
          p=\${2#-}
          w=$(who "$p")
          [ -n "$w" ] || return 1
          [ "$1" != -0 ] || return 0
          echo "tick=$(cat "$W/tick") $1 $2 -> $w" >>"$LOG"
          if [ "$2" = "-5001" ]; then
            echo "tick=$(cat "$W/tick") $1 5002 (via -5001) -> $(who 5002)" >>"$LOG"
            [ "$SC" = once ] && printf '' >"$W/t5002"
          fi
          case "$1" in
            -TERM) printf '' >"$W/t$p" ;;
            -KILL) printf '' >"$W/k$p" ;;
          esac
        }
        stop_instance_shims
      `;
      const res = spawnSync("sh", ["-c", script, "sh", libPath, simDir, scenario, osName], {
        env: { PATH: process.env.PATH, HOME: join(root, "home") },
        encoding: "utf8",
      });
      return { code: res.status ?? 1, stdout: res.stdout ?? "", stderr: res.stderr ?? "", log: readFileSync(logFile, "utf8") };
    };

    const reused = runSim("reuse", "linux");
    assert.equal(reused.code, 0, reused.stderr);
    assert.doesNotMatch(reused.log, /STRANGER/, `reused pids must never be signalled:\n${reused.log}`);
    assert.match(reused.log, /tick=20 -KILL -6001/, "stubborn original child still receives SIGKILL");
    assert.match(reused.stdout, /Stopped 1 terminal and 1 agent session from instance default/);
    assert.doesNotMatch(reused.stderr, /5000/, "reused pid must not be reported as still alive");

    // Early PID reuse between snapshot and recording start time (both Linux and macOS),
    // including strangers reusing both leader and member pids in the same pgid layout.
    for (const sc of ["early", "early_group"]) {
      for (const osName of ["linux", "macos"]) {
        const early = runSim(sc, osName);
        assert.equal(early.code, 0, early.stderr);
        assert.doesNotMatch(early.log, /STRANGER/, `${sc}-reused pids on ${osName} must never be signalled:\n${early.log}`);
        assert.doesNotMatch(early.log, /-5001/, `${sc}-reused child 5001 on ${osName} must not be signalled:\n${early.log}`);
        assert.doesNotMatch(early.log, /5002/, `${sc}-reused member 5002 on ${osName} must not be signalled:\n${early.log}`);
        if (osName === "macos") {
          assert.doesNotMatch(early.log, / 5000 /, `${sc}-reused shim 5000 on macOS must not be signalled:\n${early.log}`);
          assert.match(early.stderr, /left unverified terminal process pid 5000 running \(command line no longer matches snapshot\)/);
        }
      }
    }

    // Group member receives TERM only once (via -5001), never a second direct TERM
    const once = runSim("once", "linux");
    assert.equal(once.code, 0, once.stderr);
    const termHits5002 = once.log.split("\n").filter((l) => l.includes("-TERM") && l.includes("5002"));
    assert.equal(termHits5002.length, 1, `member 5002 must receive TERM exactly once:\n${once.log}`);
    assert.doesNotMatch(once.log, /-TERM 5002 ->/, `member 5002 must not also get direct -TERM:\n${once.log}`);

    const memberOnly = runSim("member_only", "linux");
    assert.equal(memberOnly.code, 0, memberOnly.stderr);
    assert.doesNotMatch(memberOnly.log, /tick=20 -KILL -5001/, "dead group leader's pgid must not receive SIGKILL");
    assert.match(memberOnly.log, /tick=20 -KILL 5002/, "surviving verified group member is signalled individually");

    // When a child survives SIGKILL after its shim died, warn instead of printing "Stopped ..."
    const stubborn = runSim("stubborn_child", "linux");
    assert.equal(stubborn.code, 0, stubborn.stderr);
    assert.doesNotMatch(stubborn.stdout, /Stopped 1 terminal and 1 agent session/);
    assert.match(stubborn.stderr, /some processes from instance default did not exit \(pids: 6001\)/);

    // When start times become unreadable before any signal is sent, warn instead of printing "Stopped ..."
    const unreadable = runSim("unreadable", "linux");
    assert.equal(unreadable.code, 0, unreadable.stderr);
    assert.equal(unreadable.log.trim(), "", "no signals sent when start times are unreadable");
    assert.doesNotMatch(unreadable.stdout, /Stopped 1 terminal/);
    assert.match(unreadable.stderr, /could not verify or signal 1 terminal and 1 agent session from instance default \(already exited or changed identity\)/);
  });

  test("parses Linux /proc/<pid>/stat field 22 even when comm contains spaces, parentheses, or newlines", () => {
    const statDir = mkdtempSync(join(root, "proc-stat-"));
    const fields3to21 = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18";
    for (const [name, content] of [
      ["parens", `4242 (my (weird) cmd) ${fields3to21} 987654321 0 0\n`],
      ["newline", `4243 (line1\nline2) ${fields3to21} 123456789 0 0\n`],
    ]) {
      const statFile = join(statDir, name);
      writeFileSync(statFile, content);
      const out = execFileSync(
        "sh",
        [
          "-c",
          '. "$1"; OS=linux; STAT_PATH=$2; proc_stat_file() { printf "%s" "$STAT_PATH"; }; proc_start 4242',
          "sh",
          libraryOfRepo(),
          statFile,
        ],
        { env: { PATH: process.env.PATH, HOME: join(root, "home") }, encoding: "utf8" },
      ).trim();
      assert.equal(out, name === "parens" ? "987654321" : "123456789", name);
    }
  });

  test("macOS args check warns when command line changes and preserves trailing full-width space", () => {
    const home = mkdtempSync(join(root, "macos-args-"));
    const dataDir = join(home, ".local/share/remote-hand");
    const binDir = join(dataDir, "bin");
    mkdirSync(binDir, { recursive: true });
    const bin = join(binDir, "remote-hand-server");
    writeFileSync(bin, "#!/bin/sh\n");
    chmodSync(bin, 0o755);
    const uid = process.getuid();

    // 1. Live args mismatch while pid is still alive -> warns (never silently skips)
    const mismatch = spawnSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          OS=macos
          CONFLICT=""
          list_procs() {
            printf '93001 1 %s 93001 %s pty-shim --socket /tmp/m.sock --exit-file %s/instances/default/pty-shims/m.exit -- /bin/sh\\n' \
              "${uid}" "$BIN" "$DATA_DIR"
          }
          proc_start() { echo "Fri Dec 25 03:00:00 2026"; }
          proc_args() { echo "/usr/bin/other-program"; }
          pid_alive() { return 0; }
          stop_instance_shims
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" }, encoding: "utf8" },
    );
    assert.equal(mismatch.status, 0, mismatch.stderr);
    assert.match(mismatch.stderr, /left unverified terminal process pid 93001 running \(command line no longer matches snapshot\)/);

    // 2. Trailing full-width space (U+3000) trimmed identically in snapshot and live proc_args -> matched & stopped
    const fullWidth = spawnSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          OS=macos
          CONFLICT=""
          fw_args="$BIN pty-shim --socket /tmp/fw.sock --exit-file $DATA_DIR/instances/default/pty-shims/fw.exit -- /bin/sh arg\u3000"
          list_procs() {
            printf '93002 1 %s 93002 %s\\n' "${uid}" "$fw_args"
          }
          ps() {
            case "$2" in
              pgid=) echo 999 ;;
              args=) printf '%s\\n' "$fw_args" ;;
              lstart=) echo "Fri Dec 25 03:00:01 2026" ;;
              stat=) echo S ;;
            esac
          }
          kill() { [ "$1" = -0 ] && return 1; return 0; }
          pid_alive() { return 0; }
          same_proc_strict() { return 1; }
          stop_instance_shims
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" }, encoding: "utf8" },
    );
    assert.equal(fullWidth.status, 0, fullWidth.stderr);
    assert.match(fullWidth.stdout, /Stopping 1 terminal from instance default\.\.\./);
    assert.doesNotMatch(fullWidth.stderr, /command line no longer matches snapshot/);
  });

  test("uninstall still removes the binary and marker when TMPDIR is unusable", () => {
    const home = mkdtempSync(join(root, "bad-tmpdir-"));
    const dataDir = join(home, ".local/share/remote-hand");
    const binDir = join(dataDir, "bin");
    const cfgDir = join(home, ".config/remote-hand");
    mkdirSync(binDir, { recursive: true });
    mkdirSync(cfgDir, { recursive: true });
    const bin = join(binDir, "remote-hand-server");
    writeFileSync(bin, "#!/bin/sh\n");
    writeFileSync(join(cfgDir, "droppen-install.env"), "label=droppen\nservice=none\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n");

    const res = spawnSync(
      "sh",
      [
        "-c",
        '. "$1"; set_paths; OS=linux; USER_UNIT_DIR="$HOME/.config/systemd/user"; check_platform() { :; }; service_stop() { :; }; do_uninstall',
        "sh",
        libraryOfRepo(),
      ],
      {
        env: { PATH: process.env.PATH, HOME: home, TMPDIR: join(root, "does-not-exist"), LANG: "en_US.UTF-8" },
        encoding: "utf8",
      },
    );
    assert.equal(res.status, 0, res.stderr);
    assert.match(res.stderr, /could not create a temporary directory.*continuing uninstall/);
    assert.ok(!existsSync(bin), "binary must still be removed even if mktemp fails");
    assert.match(res.stdout, /Droppen is uninstalled/);
    assert.match(readFileSync(join(cfgDir, "droppen-install.env"), "utf8"), /^service=$/m);
  });

  test("corrupted instance= in marker does not redirect uninstall INSTANCE or LOCK", () => {
    const home = mkdtempSync(join(root, "bad-inst-"));
    const cfgDir = join(home, ".config/remote-hand");
    const binDir = join(home, ".local/share/remote-hand/bin");
    mkdirSync(cfgDir, { recursive: true });
    mkdirSync(binDir, { recursive: true });
    writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
    writeFileSync(join(cfgDir, "droppen-install.env"), "label=droppen\nservice=none\ninstance=../../evil\nport=8700\nversion=v9.9.9\nrestart=\n");

    const out = execFileSync(
      "sh",
      [
        "-c",
        '. "$1"; set_paths; OS=linux; USER_UNIT_DIR="$HOME/.config/systemd/user"; check_platform() { :; }; service_stop() { echo "LOCK=$LOCK INST=$INSTANCE"; }; stop_instance_shims() { :; }; do_uninstall',
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" }, encoding: "utf8" },
    );
    assert.match(out, /INST=default\n/);
    assert.match(out, /\/instances\/default\/lock INST=default/);
  });

  test("install_binary removes stale .installer-new files and directories from earlier interrupted runs", () => {
    const home = mkdtempSync(join(root, "stale-stage-"));
    const binDir = join(home, ".local/share/remote-hand/bin");
    mkdirSync(binDir, { recursive: true });
    const staleFile = join(binDir, ".installer-new");
    const staleDir = join(binDir, ".installer-new.old999");
    const currentStage = join(binDir, ".installer-new.cur123");
    mkdirSync(staleDir, { recursive: true });
    mkdirSync(currentStage, { recursive: true });
    writeFileSync(staleFile, "stale");
    writeFileSync(join(staleDir, "droppen"), "stale");
    const newBin = join(currentStage, "droppen");
    writeFileSync(newBin, "#!/bin/sh\necho 9.9.9\n");
    chmodSync(newBin, 0o755);

    execFileSync(
      "sh",
      [
        "-c",
        '. "$1"; set_paths; VERSION=v9.9.9; PORT=8700; MARKER_SERVICE=none; NEW="$2"; STAGED="$3"; NEW_VERSION="9.9.9"; install_binary',
        "sh",
        libraryOfRepo(),
        newBin,
        currentStage,
      ],
      { env: { PATH: process.env.PATH, HOME: home } },
    );
    assert.ok(!existsSync(staleFile), "legacy .installer-new file removed");
    assert.ok(!existsSync(staleDir), "stale .installer-new.* dir removed");
    assert.ok(!existsSync(currentStage), "current staging dir removed");
    assert.ok(existsSync(join(binDir, "remote-hand-server")), "new binary installed");
  });

  test("--help documents that --uninstall stops running terminals and agent sessions while keeping data", () => {
    const help = execFileSync("sh", [INSTALL, "--help"], { encoding: "utf8" });
    assert.match(help, /--uninstall.*terminals\/agent sessions.*keep the data/);
  });

  test("handles HOME with backslashes or ' --', and warns on mangled non-ASCII HOME paths", () => {
    const uid = process.getuid();
    for (const dirName of ["home --flag", "home\\slash"]) {
      const home = join(root, dirName);
      const dataDir = join(home, ".local/share/remote-hand");
      const binDir = join(dataDir, "bin");
      mkdirSync(binDir, { recursive: true });
      const bin = join(binDir, "remote-hand-server");
      writeFileSync(bin, "#!/bin/sh\n");
      chmodSync(bin, 0o755);
      const res = execFileSync(
        "sh",
        [
          "-c",
          `
            . "$1"
            set_paths
            OS=macos
            CONFLICT=""
            list_procs() {
              printf '%s 1 %s %s %s pty-shim --socket /tmp/x.sock --exit-file %s/instances/default/pty-shims/a.exit -- /bin/sh\\n' \
                "91234" "${uid}" "91234" "$BIN" "$DATA_DIR"
            }
            proc_args() {
              printf '%s pty-shim --socket /tmp/x.sock --exit-file %s/instances/default/pty-shims/a.exit -- /bin/sh\\n' \
                "$BIN" "$DATA_DIR"
            }
            proc_start() { echo "Fri Dec 25 02:00:00 2026"; }
            pid_alive() { return 0; }
            same_proc_strict() { return 1; }
            stop_instance_shims
          `,
          "sh",
          libraryOfRepo(),
        ],
        { env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8" }, encoding: "utf8" },
      );
      assert.match(res, /Stopping 1 terminal from instance default\.\.\./, `failed for HOME dirName=${dirName}`);
    }

    // Mangled non-ASCII HOME under LC_ALL=C warns instead of silently skipping
    const home = mkdtempSync(join(root, "nonascii-"));
    const res = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          OS=macos
          CONFLICT=""
          list_procs() {
            printf '92345 1 %s 92345 /home/???/.local/share/remote-hand/bin/remote-hand-server pty-shim --socket /tmp/y.sock --exit-file /home/???/.local/share/remote-hand/instances/default/pty-shims/b.exit -- /bin/sh\\n' "${uid}"
          }
          stop_instance_shims 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, LC_ALL: "C" }, encoding: "utf8" },
    );
    assert.match(res, /left unverified terminal process pid 92345 running \(could not verify full path\)/);
  });

  test("install-service.test.mjs fails loudly on missing env vars and refuses to delete pre-existing data", () => {
    const serviceTest = fileURLToPath(new URL("./install-service.test.mjs", import.meta.url));
    // Missing env vars -> non-zero exit (never skips!)
    assert.throws(() => {
      execFileSync("node", ["--test", serviceTest], {
        env: { PATH: process.env.PATH, HOME: join(root, "home") },
        stdio: "pipe",
      });
    }, "must fail when DROPPEN_REAL_SERVICE / DROPPEN_TEST_BIN are missing");

    // Pre-existing data dir -> fails AND keeps the data untouched!
    const existingHome = mkdtempSync(join(root, "existing-data-guard-"));
    const sentinel = join(existingHome, ".local/share/remote-hand/keep-me");
    mkdirSync(join(existingHome, ".local/share/remote-hand"), { recursive: true });
    writeFileSync(sentinel, "precious user data");
    const fakeBin = join(existingHome, "fake-droppen-server");
    writeFileSync(fakeBin, "#!/bin/sh\n");
    chmodSync(fakeBin, 0o755);
    const mode = process.platform === "darwin" ? "launchd" : "systemd-user";
    assert.throws(() => {
      execFileSync("node", ["--test", serviceTest], {
        env: {
          PATH: process.env.PATH,
          HOME: existingHome,
          DROPPEN_REAL_SERVICE: mode,
          DROPPEN_TEST_BIN: fakeBin,
        },
        stdio: "pipe",
      });
    }, "must refuse to run when data dir already exists");
    assert.equal(readFileSync(sentinel, "utf8"), "precious user data", "pre-existing user data must remain untouched");
  });
});

describe("install.sh / docs / release-notes / enroll / INSTALL-linux one-time code button names match my.droppen.app UI", () => {
  const repoRoot = fileURLToPath(new URL("..", import.meta.url));

  // Extract the exact English label rendered inside t("...") for a UI element,
  // so renaming any button in the web UI makes this test fail immediately.
  function uiLabel(relPath, pattern, description) {
    const src = readFileSync(join(repoRoot, relPath), "utf8");
    const m = src.match(pattern);
    assert.ok(m && m[1], `could not locate ${description} in ${relPath}`);
    return m[1];
  }

  test("all installer, docs, release-notes, enroll, and Linux tarball instructions name the four current UI buttons", () => {
    const devicesTitle = uiLabel(
      "web/src/features/cloud/devices.tsx",
      /data-testid="devices-title"[^>]*>[\s\S]*?\{t\("([^"]+)"\)\}/,
      "devices page title",
    );
    const addDeviceBtn = uiLabel(
      "web/src/features/cloud/devices.tsx",
      /data-testid="add-device"[\s\S]*?\{t\("([^"]+)"\)\}/,
      "add a device button",
    );
    const addComputerChoice = uiLabel(
      "web/src/features/cloud/add-chooser.tsx",
      /testId:\s*"add-computer"[\s\S]*?title:\s*t\("([^"]+)"\)/,
      "AddChooser AI device choice",
    );
    const showCodeBtn = uiLabel(
      "web/src/features/cloud/add-computer.tsx",
      /data-testid="add-computer-code"[^>]*>[\s\S]*?\{t\("([^"]+)"\)\}/,
      "show a one-time code button",
    );

    const labels = [devicesTitle, addDeviceBtn, addComputerChoice, showCodeBtn];
    const stale = `${devicesTitle} → add a device that runs AI → ${showCodeBtn}`;
    const normalize = (text) => text.replace(/\*/g, "").replace(/\s+/g, " ");

    const whereCodes = execFileSync(
      "sh",
      ["-c", '. "$1"; printf "%s" "$WHERE_CODES"', "sh", libraryOfRepo()],
      { env: { PATH: process.env.PATH, HOME: join(root, "home") }, encoding: "utf8" },
    );
    const installSrc = readFileSync(INSTALL, "utf8");
    const headerText = installSrc
      .split("\n")
      .slice(0, 40)
      .map((l) => l.replace(/^#\s*/, ""))
      .join(" ");
    const helpText = execFileSync("sh", [INSTALL, "--help"], { encoding: "utf8" });

    const surfaces = [
      ["scripts/install.sh WHERE_CODES", whereCodes],
      ["scripts/install.sh header", headerText],
      ["scripts/install.sh --help", helpText],
      ["docs/install.md", readFileSync(join(repoRoot, "docs/install.md"), "utf8")],
      ["scripts/release-notes.sh", readFileSync(join(repoRoot, "scripts/release-notes.sh"), "utf8")],
      ["crates/droppen-agent/src/enroll.rs", readFileSync(join(repoRoot, "crates/droppen-agent/src/enroll.rs"), "utf8")],
      [".github/scripts/INSTALL-linux.txt.in", readFileSync(join(repoRoot, ".github/scripts/INSTALL-linux.txt.in"), "utf8")],
    ];

    for (const [name, raw] of surfaces) {
      const text = normalize(raw);
      assert.ok(!text.includes(stale), `${name} must not keep stale 3-step button path`);
      let cursor = -1;
      for (const label of labels) {
        const idx = text.indexOf(label, cursor + 1);
        assert.ok(idx > cursor, `${name} must include UI button "${label}" in order`);
        cursor = idx;
      }
      assert.match(text, /if it asks/, `${name} must note that "${addComputerChoice}" only appears when asked`);
    }
  });
});

describe("install.sh uninstall code-server cleanup", () => {
  const isAlive = (pid) => {
    try {
      process.kill(pid, 0);
      const stat = execFileSync("ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).trim();
      return stat !== "" && !stat.startsWith("Z");
    } catch {
      return false;
    }
  };

  function makeStubCodeServer(dir, name = "code-server") {
    const file = join(dir, name);
    writeFileSync(
      file,
      [
        "#!/bin/sh",
        'if [ "${CS_IGNORE_TERM:-0}" = 1 ]; then trap "" TERM; fi',
        'if [ "${CS_SPAWN_CHILD:-0}" = 1 ]; then',
        '  sleep 60 &',
        '  printf "%s\\n" "$!" > "${CS_CHILD_PID_FILE}"',
        "fi",
        "while :; do sleep 1; done",
      ].join("\n") + "\n",
    );
    chmodSync(file, 0o755);
    return file;
  }

  test("stops confirmed code-server instances (even with exported COLUMNS=80 and SIGTERM-ignoring/children) while leaving other instances, user code-server, and unrelated processes alone", async () => {
    const home = mkdtempSync(join(root, "cs home "));
    const stubDir = join(home, "stubs");
    mkdirSync(stubDir, { recursive: true });
    const stub = makeStubCodeServer(stubDir, "code-server");
    const otherBin = makeStubCodeServer(stubDir, "unrelated-tool");

    const defApp1 = join(home, ".local/share/remote-hand/instances/default/apps/app-1-long-id-for-columns-check");
    const defApp2 = join(home, ".local/share/remote-hand/instances/default/apps/app-2");
    const otherInstApp = join(home, ".local/share/remote-hand/instances/other/apps/app-3");
    const userApp = join(home, "my-own-vscode-data");
    for (const d of [defApp1, defApp2, otherInstApp, userApp]) mkdirSync(d, { recursive: true });

    const childPidFile = join(home, "cs-child.pid");
    const spawned = [];
    const launch = (cmd, args, extraEnv = {}) => {
      const p = spawn(cmd, args, {
        detached: true,
        stdio: "ignore",
        env: { PATH: process.env.PATH, ...extraEnv },
      });
      spawned.push(p);
      return p;
    };

    try {
      // 1. Confirmed default-instance code-server (graceful TERM + child + >200-char cmdline for COLUMNS=80 check)
      const cs1 = launch(
        stub,
        [
          "--bind-addr", "127.0.0.1:18801",
          "--auth", "none",
          "--disable-telemetry",
          "--disable-update-check",
          "--disable-workspace-trust",
          "--user-data-dir", defApp1,
          "--extensions-dir", join(home, ".local/share/code-server/extensions"),
          home,
        ],
        { CS_SPAWN_CHILD: "1", CS_CHILD_PID_FILE: childPidFile },
      );
      // 2. Confirmed default-instance code-server that ignores SIGTERM (must be SIGKILLed)
      const cs2 = launch(
        stub,
        ["--bind-addr=127.0.0.1:18802", "--auth=none", "--user-data-dir=" + defApp2, home],
        { CS_IGNORE_TERM: "1" },
      );
      // 3. Another Droppen instance's code-server (must stay alive)
      const otherInst = launch(stub, [
        "--bind-addr", "127.0.0.1:18803", "--auth", "none", "--user-data-dir", otherInstApp, home,
      ]);
      // 4. User's own code-server (different --user-data-dir, must stay alive)
      const userOwn = launch(stub, [
        "--bind-addr", "127.0.0.1:18804", "--auth", "none", "--user-data-dir", userApp, home,
      ]);
      // 5. User's own code-server with password auth pointing into default apps dir (uncertain -> left alone + warned)
      const missingFlags = launch(stub, [
        "--bind-addr", "127.0.0.1:18805", "--auth", "password", "--user-data-dir", defApp1, home,
      ]);
      // 6. Unrelated process mentioning the same flags/path without code-server name (uncertain -> left alone + warned)
      const unknownExe = launch(otherBin, [
        "--bind-addr", "127.0.0.1:18806", "--auth", "none", "--user-data-dir", defApp1, home,
      ]);

      // Wait for cs1's child pid file to appear.
      const deadline = Date.now() + 5000;
      while (!existsSync(childPidFile) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 50));
      }
      assert.ok(existsSync(childPidFile), "cs1 child pid file created");
      const childPid = Number(readFileSync(childPidFile, "utf8").trim());
      assert.ok(childPid > 1 && isAlive(childPid), "cs1 child is running");

      const out = execFileSync(
        "sh",
        ["-c", '. "$1"; set_paths; CONFLICT=""; stop_instance_code_servers 2>&1', "sh", libraryOfRepo()],
        { env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8", COLUMNS: "80" }, encoding: "utf8" },
      );

      assert.match(out, /Stopping 2 VS Code \(code-server\) instances from instance default\.\.\./);
      assert.match(out, /Stopped 2 VS Code \(code-server\) instances from instance default/);
      assert.match(out, new RegExp(`Left pid ${missingFlags.pid} running: it may be VS Code opened from Droppen, but this could not be confirmed \\(missing expected --bind-addr.*Check it with: ps -ww -o pid,args -p ${missingFlags.pid}`));
      assert.match(out, new RegExp(`Left pid ${unknownExe.pid} running: it may be VS Code opened from Droppen, but this could not be confirmed \\(could not confirm code-server executable\\)\\. Check it with: ps -ww -o pid,args -p ${unknownExe.pid}`));
      assert.doesNotMatch(out, /Stop it with: kill/, "unverified processes must not suggest kill");
      assert.doesNotMatch(out, /has no password/, "unverified processes must not assert no password");

      assert.equal(isAlive(cs1.pid), false, "cs1 must be stopped even when COLUMNS=80 is exported");
      assert.equal(isAlive(childPid), false, "cs1 child must be stopped");
      assert.equal(isAlive(cs2.pid), false, "SIGTERM-ignoring cs2 must be stopped via SIGKILL");
      assert.equal(isAlive(otherInst.pid), true, "other Droppen instance code-server must stay running");
      assert.equal(isAlive(userOwn.pid), true, "user's own code-server must stay running");
      assert.equal(isAlive(missingFlags.pid), true, "unverified (auth=password) code-server must stay running");
      assert.equal(isAlive(unknownExe.pid), true, "unverified (unknown exe) process must stay running");
    } finally {
      for (const p of spawned) {
        try { process.kill(-p.pid, "SIGKILL"); } catch {}
        try { process.kill(p.pid, "SIGKILL"); } catch {}
      }
    }
  });

  test("never signals unrelated commands that mention code-server in arguments, and verifies NUL-delimited /proc/<pid>/cmdline on Linux", () => {
    const uid = process.getuid();
    const home = mkdtempSync(join(root, "cs-m1-"));
    const appDir = join(home, ".local/share/remote-hand/instances/default/apps/0b7c");
    mkdirSync(appDir, { recursive: true });
    const sigLog = join(home, "m1-sig.log");

    // 1. Counterexamples: codex exec, grep, node gemini -p, claude -p, and >2-token head (bash script.sh arg)
    //    must NEVER be signalled; unverified warnings must not suggest kill or assert no password;
    //    unverified PIDs that already exited (57006) must stay silent.
    const fakeProc = join(home, "no-proc");
    const counterOut = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          pid_alive() { [ "$1" != 57006 ]; }
          list_procs() {
            printf '57001 1 %s 57001 codex exec why is /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s still running\\n' "${uid}" "$APP_DIR"
            printf '57002 1 %s 57002 grep /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s /tmp/log\\n' "${uid}" "$APP_DIR"
            printf '57003 1 %s 57003 node /usr/local/bin/gemini -p why is /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s still running\\n' "${uid}" "$APP_DIR"
            printf '57004 1 %s 57004 claude -p why is /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s still running\\n' "${uid}" "$APP_DIR"
            printf '57005 1 %s 57005 bash /x/code-server-notes.sh why --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s\\n' "${uid}" "$APP_DIR"
            printf '57006 1 %s 57006 grep /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir %s /tmp/gone\\n' "${uid}" "$APP_DIR"
          }
          kill() { printf '%s\\n' "$*" >> "$SIG_LOG"; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_DIR: appDir, SIG_LOG: sigLog, NO_PROC: fakeProc }, encoding: "utf8" },
    );
    assert.equal(existsSync(sigLog), false, "none of codex/grep/gemini/claude/3-token bash may be signalled");
    for (const pid of ["57001", "57002", "57003", "57004", "57005"]) {
      assert.match(counterOut, new RegExp(`Left pid ${pid} running: it may be VS Code opened from Droppen, but this could not be confirmed \\(could not confirm code-server executable\\)\\. Check it with: ps -ww -o pid,args -p ${pid}`));
    }
    assert.doesNotMatch(counterOut, /57006/, "already-exited unverified pid must not be warned");
    assert.doesNotMatch(counterOut, /\bkill\b/, "unverified warning must not mention kill");
    assert.doesNotMatch(counterOut, /has no password/, "unverified warning must not assert no password");

    // 1b. HOME=/H must not infinite-loop in replace_prefix and still matches genuine code-server.
    const slashHLog = join(home, "slash-h.log");
    const slashHArgs = "/H/.local/lib/code-server/lib/node /H/.local/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir /H/.local/share/remote-hand/instances/default/apps/0b7c /H";
    execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          HOME=/H
          set_paths
          CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() { printf '57099 1 %s 57099 %s\\n' "${uid}" "$SLASH_H_ARGS"; }
          proc_start() { printf 'tok-57099\\n'; }
          proc_args() { printf '%s\\n' "$SLASH_H_ARGS"; }
          proc_pgid() { echo 57099; }
          alive_57099=1
          pid_alive() { [ "$alive_57099" = 1 ]; }
          kill() { printf '%s\\n' "$*" >> "$SLASH_H_LOG"; alive_57099=0; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, SLASH_H_ARGS: slashHArgs, SLASH_H_LOG: slashHLog, NO_PROC: fakeProc }, encoding: "utf8", timeout: 5000 },
    );
    assert.deepEqual(readFileSync(slashHLog, "utf8").trim().split("\n"), ["-TERM -57099"], "HOME=/H terminates and matches genuine code-server");

    // 2. Linux /proc/<pid>/cmdline NUL-delimited verification rejects spoofed space-embedded args
    //    while accepting real NUL-separated code-server argv.
    const goodCmdline = join(home, "good.cmdline");
    writeFileSync(
      goodCmdline,
      ["/usr/lib/code-server/lib/node", "/usr/lib/code-server", "--bind-addr", "127.0.0.1:41000", "--auth", "none", "--user-data-dir", appDir, home].join("\0") + "\0",
    );
    const badCmdline = join(home, "bad.cmdline");
    writeFileSync(
      badCmdline,
      ["/usr/lib/code-server/lib/node", "/usr/lib/code-server", "--user-data-dir", `${appDir} --auth none --bind-addr 127.0.0.1:41000`].join("\0") + "\0",
    );
    const cmdSigLog = join(home, "cmdline-sig.log");
    const goodSnap = `/usr/lib/code-server/lib/node /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir ${appDir} ${home}`;
    const badSnap = `/usr/lib/code-server/lib/node /usr/lib/code-server --user-data-dir ${appDir} --auth none --bind-addr 127.0.0.1:41000`;
    const cmdOut = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          OS=linux
          CONFLICT=""
          proc_cmdline_file() {
            if [ "$1" = 57101 ]; then printf '%s' "$GOOD_CMDLINE"; else printf '%s' "$BAD_CMDLINE"; fi
          }
          list_procs() {
            printf '57101 1 %s 57101 %s\\n' "${uid}" "$GOOD_SNAP"
            printf '57102 1 %s 57102 %s\\n' "${uid}" "$BAD_SNAP"
          }
          proc_start() { printf 'tok-%s\\n' "$1"; }
          proc_args() {
            if [ "$1" = 57101 ]; then printf '%s\\n' "$GOOD_SNAP"; else printf '%s\\n' "$BAD_SNAP"; fi
          }
          proc_pgid() { printf '%s\\n' "$1"; }
          alive_57101=1
          pid_alive() { if [ "$1" = 57101 ]; then [ "$alive_57101" = 1 ]; else return 0; fi; }
          kill() {
            printf '%s\\n' "$*" >> "$CMD_SIG_LOG"
            alive_57101=0
            return 0
          }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      {
        env: {
          PATH: process.env.PATH,
          HOME: home,
          GOOD_CMDLINE: goodCmdline,
          BAD_CMDLINE: badCmdline,
          GOOD_SNAP: goodSnap,
          BAD_SNAP: badSnap,
          CMD_SIG_LOG: cmdSigLog,
        },
        encoding: "utf8",
      },
    );
    assert.deepEqual(readFileSync(cmdSigLog, "utf8").trim().split("\n"), ["-TERM -57101"], "only genuine NUL-delimited code-server is signalled");
    assert.match(cmdOut, /Left pid 57102 running: it may be VS Code opened from Droppen, but this could not be confirmed \(could not confirm code-server executable from \/proc\/57102\/cmdline\)\. Check it with: ps -ww -o pid,args -p 57102/);
    assert.doesNotMatch(cmdOut, /\bkill\b/, "unverified cmdline warning must not mention kill");
  });

  test("deduplicates child code-server workers, avoids double TERM, warns clearly on left-running / mangled / failed checks, and enforces all four family-verification guards", () => {
    const uid = process.getuid();
    const home = mkdtempSync(join(root, "cs-edge-"));
    const appDir = join(home, ".local/share/remote-hand/instances/default/apps/app-x");
    mkdirSync(appDir, { recursive: true });
    const args = `/usr/lib/code-server/lib/node /usr/lib/code-server --bind-addr 127.0.0.1:8710 --auth none --user-data-dir ${appDir} ${home}`;
    const noProc = join(home, "no-proc");

    // 1. Leader (51000, pgid 51000) + child worker (51001, ppid 51000, pgid 51000, same args)
    //    + grandchild (51002, ppid 51001, pgid 51000): counted as 1 instance, single -TERM -51000!
    const sigLog = join(home, "sig.log");
    const singleTermOut = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() {
            printf '51000 1 %s 51000 %s\\n' "${uid}" "$APP_ARGS"
            printf '51001 51000 %s 51000 %s\\n' "${uid}" "$APP_ARGS"
            printf '51002 51001 %s 51000 /usr/lib/code-server/lib/node worker.js\\n' "${uid}"
          }
          proc_start() { printf 'tok-%s\\n' "$1"; }
          proc_args() { printf '%s\\n' "$APP_ARGS"; }
          proc_pgid() { printf '51000\\n'; }
          proc_ppid_pgid() { printf '51000 51000\\n'; }
          alive_51000=1
          pid_alive() { [ "$alive_51000" = 1 ]; }
          kill() {
            printf '%s\\n' "$*" >> "$SIG_LOG"
            alive_51000=0
            return 0
          }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, SIG_LOG: sigLog, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.match(singleTermOut, /Stopping 1 VS Code \(code-server\) instance from instance default\.\.\./);
    assert.match(singleTermOut, /Stopped 1 VS Code \(code-server\) instance from instance default/);
    const signals = readFileSync(sigLog, "utf8").trim().split("\n");
    assert.deepEqual(signals, ["-TERM -51000"], "group leader signalled once as process group, no double TERM on child/member");

    // 2. PID reuse: proc_args changed after snapshot -> unverified warning, ZERO signals
    const reuseLog = join(home, "reuse.log");
    const reuseOut = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() { printf '52000 1 %s 52000 %s\\n' "${uid}" "$APP_ARGS"; }
          proc_start() { printf 'tok-new\\n'; }
          proc_args() { printf '/usr/bin/sleep 999\\n'; }
          pid_alive() { return 0; }
          kill() { printf '%s\\n' "$*" >> "$REUSE_LOG"; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, REUSE_LOG: reuseLog, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.match(reuseOut, /Left pid 52000 running: it may be VS Code opened from Droppen, but this could not be confirmed \(command line no longer matches snapshot\)\. Check it with: ps -ww -o pid,args -p 52000/);
    assert.doesNotMatch(reuseOut, /\bkill\b/, "reused-PID warning must not suggest kill");
    assert.doesNotMatch(reuseOut, /has no password/, "reused-PID warning must not assert no password");
    assert.equal(existsSync(reuseLog), false, "reused PID must never be signalled");

    // 3. CONFLICT, SELF, mangled non-ASCII HOME (even when exe name is unrecognizable), and empty snapshot / check failure
    const guardOut = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          pid_alive() { return 0; }
          CONFLICT="another service owns bin"
          list_procs() { printf '53000 1 %s 53000 %s\\n' "${uid}" "$APP_ARGS"; }
          kill() { echo "MUST_NOT_KILL $*"; return 0; }
          stop_instance_code_servers 2>&1
          CONFLICT=""
          list_procs() {
            printf '54000 1 %s 54000 %s\\n' "${uid}" "$APP_ARGS"
            printf '%s 54000 %s 54000 sh -c uninstall\\n' "$$" "${uid}"
            printf '55000 1 %s 55000 /home/???/unrecognized-bin --user-data-dir /home/???/.local/share/remote-hand/instances/default/apps/mangled\\n' "${uid}"
          }
          stop_instance_code_servers 2>&1
          list_procs() { :; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, LC_ALL: "C", NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.doesNotMatch(guardOut, /MUST_NOT_KILL/);
    assert.match(guardOut, /Left pid 53000 running: it may be VS Code opened from Droppen, but this could not be confirmed \(another service owns bin\)\. Check it with: ps -ww -o pid,args -p 53000/);
    assert.match(guardOut, /VS Code \(code-server\) is still running \(pid 54000; this uninstall is running inside it\) and has no password: anyone using this computer can open it\. Stop it with: kill 54000/);
    assert.match(guardOut, /Left pid 55000 running: it may be VS Code opened from Droppen, but this could not be confirmed \(could not verify full path\)\. Check it with: ps -ww -o pid,args -p 55000/);
    assert.match(guardOut, /VS Code opened from Droppen may still be running \(could not inspect running processes\).*find it with: ps -ww -eo pid,args \| grep code-server/);

    // 4. Four family-verification protections (deleting ANY one of these guards must turn this test red):
    // 4a. Child ppid/pgid re-verification: 56001 changed ppid before recording -> must NOT be signalled.
    const g1Log = join(home, "g1.log");
    execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"; set_paths; CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() {
            printf '56000 1 %s 4000 %s\\n' "${uid}" "$APP_ARGS"
            printf '56001 56000 %s 56001 /usr/lib/code-server/lib/node worker.js\\n' "${uid}"
          }
          proc_start() { printf 'tok-%s\\n' "$1"; }
          proc_args() { printf '%s\\n' "$APP_ARGS"; }
          proc_pgid() { if [ "$1" = 56000 ]; then echo 4000; else echo 56001; fi; }
          proc_ppid_pgid() { echo "1 56001"; }
          dead_56000=0
          pid_alive() { [ "$1" = 56000 ] && [ "$dead_56000" = 1 ] && return 1; return 0; }
          kill() { printf '%s\\n' "$*" >> "$LOG"; [ "$2" = 56000 ] && dead_56000=1; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, LOG: g1Log, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.deepEqual(readFileSync(g1Log, "utf8").trim().split("\n"), ["-TERM 56000"], "child failing ppid/pgid check must not be signalled");

    // 4b. Group leader must pass verification before group members are recorded:
    //     child 56101 fails ppid check, while member 56102 still reports pgid 56101 -> 56102 must NOT be signalled.
    const g2Log = join(home, "g2.log");
    execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"; set_paths; CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() {
            printf '56100 1 %s 4000 %s\\n' "${uid}" "$APP_ARGS"
            printf '56101 56100 %s 56101 /usr/lib/code-server/lib/node child-leader\\n' "${uid}"
            printf '56102 56101 %s 56101 /usr/lib/code-server/lib/node member\\n' "${uid}"
          }
          proc_start() { printf 'tok-%s\\n' "$1"; }
          proc_args() { printf '%s\\n' "$APP_ARGS"; }
          proc_pgid() { if [ "$1" = 56100 ]; then echo 4000; else echo 56101; fi; }
          proc_ppid_pgid() { echo "1 56101"; }
          dead_56100=0
          pid_alive() { [ "$1" = 56100 ] && [ "$dead_56100" = 1 ] && return 1; return 0; }
          kill() { printf '%s\\n' "$*" >> "$LOG"; [ "$2" = 56100 ] && dead_56100=1; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, LOG: g2Log, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.deepEqual(readFileSync(g2Log, "utf8").trim().split("\n"), ["-TERM 56100"], "member of unverified group leader must not be signalled");

    // 4c. Member pgid re-verification: leader 56200 is verified (so pgid 56200 is confirmed),
    //     but member 56202 now reports pgid 9999; leader then exits before TERM so members_file runs -> 56202 must NOT be signalled.
    const g3Log = join(home, "g3.log");
    execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"; set_paths; CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() {
            printf '56200 1 %s 56200 %s\\n' "${uid}" "$APP_ARGS"
            printf '56201 56200 %s 56200 /usr/lib/code-server/lib/node child\\n' "${uid}"
            printf '56202 56201 %s 56200 /usr/lib/code-server/lib/node member\\n' "${uid}"
          }
          rec_done=0
          proc_start() { printf 'tok-%s\\n' "$1"; }
          proc_args() { printf '%s\\n' "$APP_ARGS"; }
          proc_pgid() {
            if [ "$1" = 56200 ]; then echo 56200
            else : > "$HOME/rec_done"; echo 9999
            fi
          }
          proc_ppid_pgid() { echo "1 1"; }
          pid_alive() {
            if [ "$1" = 56200 ] && [ -f "$HOME/rec_done" ]; then return 1; fi
            return 0
          }
          kill() { printf '%s\\n' "$*" >> "$LOG"; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, LOG: g3Log, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.equal(existsSync(g3Log), false, "member whose pgid changed must not be signalled");

    // 4d. Leader pgid re-verification: 56300 matches args, but pgid changed from 56300 to 9999 -> must NOT be signalled.
    const g4Log = join(home, "g4.log");
    const g4Out = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"; set_paths; CONFLICT=""
          proc_stat_file() { printf '%s' "$NO_PROC"; }
          proc_cmdline_file() { printf '%s' "$NO_PROC"; }
          list_procs() { printf '56300 1 %s 56300 %s\\n' "${uid}" "$APP_ARGS"; }
          proc_start() { printf 'tok-56300\\n'; }
          proc_args() { printf '%s\\n' "$APP_ARGS"; }
          proc_pgid() { echo 9999; }
          pid_alive() { return 0; }
          kill() { printf '%s\\n' "$*" >> "$LOG"; return 0; }
          stop_instance_code_servers 2>&1
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home, APP_ARGS: args, LOG: g4Log, NO_PROC: noProc }, encoding: "utf8" },
    );
    assert.equal(existsSync(g4Log), false, "leader whose pgid changed must not be signalled");
    assert.match(g4Out, /Left pid 56300 running: it may be VS Code opened from Droppen, but this could not be confirmed \(process group changed since snapshot\)\. Check it with: ps -ww -o pid,args -p 56300/);
    assert.doesNotMatch(g4Out, /\bkill\b/, "unverified leader warning must not suggest kill");
  });

  test("do_uninstall warns before service_stop when running inside this instance's VS Code or terminal, and stays silent for other instances, AI parents, spaced code-server binary paths, neither, or broken ps", () => {
    const runUninstallCase = (mode) => {
      const prefix = mode === "spaces_home" ? "pre stop spaces " : `pre-stop-${mode}-`;
      const home = mkdtempSync(join(root, prefix));
      const dataDir = join(home, ".local/share/remote-hand");
      const binDir = join(dataDir, "bin");
      const appDir = join(dataDir, "instances/default/apps/v1");
      const otherAppDir = join(dataDir, "instances/other/apps/v1");
      const ptyDir = join(dataDir, "instances/default/pty-shims");
      mkdirSync(binDir, { recursive: true });
      mkdirSync(appDir, { recursive: true });
      mkdirSync(otherAppDir, { recursive: true });
      mkdirSync(ptyDir, { recursive: true });
      const bin = join(binDir, "remote-hand-server");
      writeFileSync(bin, "#!/bin/sh\n");
      chmodSync(bin, 0o755);
      const csArgs = `/usr/lib/code-server/lib/node /usr/lib/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir ${appDir} ${home}`;
      const ptyArgs = `${bin} pty-shim --socket /tmp/t.sock --exit-file ${ptyDir}/t1.exit -- /bin/sh`;
      const otherInstArgs = `/usr/lib/code-server/lib/node /usr/lib/code-server --bind-addr 127.0.0.1:41001 --auth none --user-data-dir ${otherAppDir} ${home}`;
      const spacedBinArgs = `/opt/my apps/code-server/lib/node /opt/my apps/code-server --bind-addr 127.0.0.1:41000 --auth none --user-data-dir ${appDir} ${home}`;
      const aiCsArgs = `codex exec why is ${csArgs} running? uninstall Droppen`;
      const aiPtyArgs = `codex exec why is ${ptyArgs} running? uninstall Droppen`;

      // Stub `ps` directly for the per-ancestor `ps -o ppid= -p` and `ps -ww -o args= -p` lookups.
      let psBody = `return 1;`;
      let parentArgs = "/bin/bash";
      if (mode === "vscode" || mode === "spaces_home") {
        // Two matched code-server ancestors (58000 top leader -> 58001 child -> 58002 shell -> $$):
        // must pick the topmost pid (58000).
        psBody = `
          case "$*" in
            *"ppid="*)
              case "$4" in
                "$$") echo 58002 ;; 58002) echo 58001 ;; 58001) echo 58000 ;; *) echo 1 ;;
              esac ;;
            *"args="*)
              p=$4; [ "$1" = -ww ] && p=$5
              case "$p" in
                58000|58001) printf '%s\\n' "$CS_ARGS" ;;
                58002) echo "/bin/bash" ;;
              esac ;;
          esac
        `;
      } else if (mode === "terminal") {
        psBody = `
          case "$*" in
            *"ppid="*)
              case "$4" in
                "$$") echo 58101 ;; 58101) echo 58100 ;; *) echo 1 ;;
              esac ;;
            *"args="*)
              p=$4; [ "$1" = -ww ] && p=$5
              case "$p" in
                58100) printf '%s\\n' "$PTY_ARGS" ;;
                58101) echo "-bash" ;;
              esac ;;
          esac
        `;
      } else if (mode !== "broken_ps") {
        if (mode === "other_instance") parentArgs = otherInstArgs;
        else if (mode === "spaces_cs_bin") parentArgs = spacedBinArgs;
        else if (mode === "ai_parent_cs") parentArgs = aiCsArgs;
        else if (mode === "ai_parent_pty") parentArgs = aiPtyArgs;
        psBody = `
          case "$*" in
            *"ppid="*)
              case "$4" in "$$") echo 58900 ;; *) echo 1 ;; esac ;;
            *"args="*) printf '%s\\n' "$PARENT_ARGS" ;;
          esac
        `;
      }

      const raw = execFileSync(
        "sh",
        [
          "-c",
          `
            . "$1"
            set_paths
            OS=macos
            LABEL=app.droppen.server
            PLIST="$HOME/fake.plist"
            printf 'plist' > "$PLIST"
            check_platform() { :; }
            find_others() { CONFLICT=""; }
            ours() { return 0; }
            our_link() { return 1; }
            report_others() { :; }
            write_marker() { :; }
            marker_get() { echo ""; }
            log_paths_note() { echo "$LOG_DIR"; }
            ps() { ${psBody} }
            sleep() { printf 'SLEEP %s\\n' "$*"; }
            service_stop() { printf 'SERVICE_STOP\\n'; }
            stop_instance_shims() { :; }
            stop_instance_code_servers() { :; }
            do_uninstall 2>&1
          `,
          "sh",
          libraryOfRepo(),
        ],
        {
          env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8", CS_ARGS: csArgs, PTY_ARGS: ptyArgs, PARENT_ARGS: parentArgs },
          encoding: "utf8",
        },
      );
      return raw.replaceAll(home, "<HOME>");
    };

    const vsMsg = "This is running in a VS Code opened from Droppen. Its page disconnects as soon as Droppen stops, but the uninstall goes on. This VS Code (pid 58000) stays open and has no password. When the uninstall is done, stop it from another terminal: kill 58000";
    for (const mode of ["vscode", "spaces_home"]) {
      const out = runUninstallCase(mode);
      assert.ok(out.includes(vsMsg), `expected VS Code pre-stop warning for ${mode}:\n${out}`);
      assert.ok(out.indexOf(vsMsg) < out.indexOf("SLEEP 1"), `${mode} warning must precede sleep 1`);
      assert.ok(out.indexOf("SLEEP 1") < out.indexOf("SERVICE_STOP"), `${mode} sleep 1 must precede service_stop`);
    }

    const termOut = runUninstallCase("terminal");
    const termMsg = "This is running in a terminal opened from Droppen. Its page disconnects as soon as Droppen stops, but the uninstall goes on. This terminal (pid 58100) stays open; when the uninstall is done, stop it from another terminal: kill 58100";
    assert.ok(termOut.includes(termMsg), `expected terminal pre-stop warning:\n${termOut}`);
    assert.ok(termOut.indexOf(termMsg) < termOut.indexOf("SLEEP 1"), "terminal warning must precede sleep 1");
    assert.ok(termOut.indexOf("SLEEP 1") < termOut.indexOf("SERVICE_STOP"), "sleep 1 must precede service_stop");

    const neitherOut = runUninstallCase("neither");
    assert.doesNotMatch(neitherOut, /This is running in a/);
    assert.doesNotMatch(neitherOut, /SLEEP 1/);
    for (const silentMode of ["broken_ps", "other_instance", "spaces_cs_bin", "ai_parent_cs", "ai_parent_pty"]) {
      assert.equal(runUninstallCase(silentMode), neitherOut, `${silentMode} output must be byte-for-byte identical to neither`);
    }
  });
});

describe("install.sh post-install login URL and url_encode", () => {
  test("url_encode percent-encodes spaces, +, %, &, =, /, angle brackets, and UTF-8 bytes under LC_ALL=C", () => {
    const cases = [
      ["alice", "alice"],
      ["a.b_c-1~", "a.b_c-1~"],
      ["a b", "a%20b"],
      ["a+b%c&d=e/f", "a%2Bb%25c%26d%3De%2Ff"],
      ["<script>", "%3Cscript%3E"],
      ["中文", "%E4%B8%AD%E6%96%87"],
      ["a b+c%d&e=f/中文", "a%20b%2Bc%25d%26e%3Df%2F%E4%B8%AD%E6%96%87"],
    ];
    for (const [input, expected] of cases) {
      const out = execFileSync(
        "sh",
        ["-c", '. "$1"; url_encode "$2"', "sh", libraryOfRepo(), input],
        { env: { PATH: process.env.PATH, HOME: join(root, "home"), LANG: "en_US.UTF-8" }, encoding: "utf8" },
      );
      assert.equal(out, expected, `url_encode(${JSON.stringify(input)})`);
    }
  });

  test("open_url appends /login?user=%22<encoded>%22 only when a new account was created and no code/enrolment applies", () => {
    const evalOpenUrl = (vars) =>
      execFileSync(
        "sh",
        ["-c", `. "$1"; URL=http://127.0.0.1:8700; ${vars}; open_url`, "sh", libraryOfRepo()],
        { env: { PATH: process.env.PATH, HOME: join(root, "home") }, encoding: "utf8" },
      );

    assert.equal(evalOpenUrl("CREATED_USER=alice; CODE=; ENROLLED="), "http://127.0.0.1:8700/login?user=%22alice%22");
    assert.equal(evalOpenUrl("CREATED_USER=1e5; CODE=; ENROLLED="), "http://127.0.0.1:8700/login?user=%221e5%22");
    assert.equal(evalOpenUrl("CREATED_USER=1.0; CODE=; ENROLLED="), "http://127.0.0.1:8700/login?user=%221.0%22");
    assert.equal(
      evalOpenUrl("CREATED_USER=123456789012345678; CODE=; ENROLLED="),
      "http://127.0.0.1:8700/login?user=%22123456789012345678%22",
    );
    assert.equal(evalOpenUrl("CREATED_USER=null; CODE=; ENROLLED="), "http://127.0.0.1:8700/login?user=%22null%22");
    assert.equal(evalOpenUrl("CREATED_USER=true; CODE=; ENROLLED="), "http://127.0.0.1:8700/login?user=%22true%22");
    assert.equal(
      evalOpenUrl("CREATED_USER='a b+c%d&中文'; CODE=; ENROLLED="),
      "http://127.0.0.1:8700/login?user=%22a%20b%2Bc%25d%26%E4%B8%AD%E6%96%87%22",
    );
    assert.equal(evalOpenUrl("CREATED_USER=; CODE=; ENROLLED="), "http://127.0.0.1:8700/", "upgrade with existing account omits ?user=");
    assert.equal(evalOpenUrl("CREATED_USER=alice; CODE=ABC-123; ENROLLED="), "http://127.0.0.1:8700/", "--code omits ?user=");
    assert.equal(evalOpenUrl("CREATED_USER=alice; CODE=; ENROLLED=1"), "http://127.0.0.1:8700/", "enrolled device omits ?user=");
  });

  test("ensure_account sets CREATED_USER on both interactive and unattended fresh installs without touching /dev/tty, and clears it on upgrade", () => {
    const home = mkdtempSync(join(root, "ensure-account-"));

    // 1. Interactive TTY path (human chooses password; controlled via has_tty + run_user_add_tty so it never blocks even inside a real terminal)
    const interactive = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          URL=http://127.0.0.1:8700
          CODE=""
          ENROLLED=""
          DROPPEN_USER=alex
          has_tty() { return 0; }
          run_user_add_tty() { return 0; }
          run_bin() {
            case "$1 $2" in
              "user list") printf 'no accounts\\n' ;;
              *) return 1 ;;
            esac
          }
          ensure_account >/dev/null
          printf '%s|%s|%s' "$CREATED_USER" "$ACCOUNT_NOTE" "$(open_url)"
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home }, encoding: "utf8" },
    );
    assert.equal(
      interactive,
      "alex|alex, with the password you just chose|http://127.0.0.1:8700/login?user=%22alex%22",
    );

    // 2. Unattended non-TTY path (installer generates password; controlled via has_tty returning 1)
    const unattended = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          URL=http://127.0.0.1:8700
          CODE=""
          ENROLLED=""
          DROPPEN_USER=1e5
          has_tty() { return 1; }
          run_bin() {
            case "$1 $2" in
              "user list") printf 'no accounts\\n' ;;
              "user add") IFS= read -r _pw; [ -n "$_pw" ] ;;
              *) return 1 ;;
            esac
          }
          ensure_account >/dev/null
          printf '%s|%s' "$CREATED_USER" "$(open_url)"
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home }, encoding: "utf8" },
    );
    assert.equal(unattended, "1e5|http://127.0.0.1:8700/login?user=%221e5%22");

    // 3. Upgrade (existing account -> CREATED_USER stays empty, open_url is plain `$URL/`)
    const upgrade = execFileSync(
      "sh",
      [
        "-c",
        `
          . "$1"
          set_paths
          URL=http://127.0.0.1:8700
          CODE=""
          ENROLLED=""
          has_tty() { return 0; }
          run_bin() {
            case "$1 $2" in
              "user list") printf 'username\\tcreated\\nalex\\t2026-01-01\\n' ;;
              *) return 1 ;;
            esac
          }
          ensure_account >/dev/null
          printf '%s|%s' "$CREATED_USER" "$(open_url)"
        `,
        "sh",
        libraryOfRepo(),
      ],
      { env: { PATH: process.env.PATH, HOME: home }, encoding: "utf8" },
    );
    assert.equal(upgrade, "|http://127.0.0.1:8700/");
  });

  test("do_install passes the prefilled URL to open (macOS) and xdg-open (Linux) on fresh install, plain URL on upgrade, and skips opening when suppressed", () => {
    const runDoInstall = ({ os, fresh, code = "", noOpen = "" }) => {
      const home = mkdtempSync(join(root, `open-browser-${os}-`));
      const fakeBin = join(home, "fakebin");
      mkdirSync(fakeBin, { recursive: true });
      const openedFile = join(home, "opened.txt");
      for (const tool of ["open", "xdg-open"]) {
        const p = join(fakeBin, tool);
        writeFileSync(p, `#!/bin/sh\nprintf '%s:%s\\n' "${tool}" "$1" >> "${openedFile}"\n`);
        chmodSync(p, 0o755);
      }
      execFileSync(
        "sh",
        [
          "-c",
          `
            . "$1"
            set_paths
            OS="${os}"
            SERVICE=systemd-user
            VERSION=v9.9.9
            CODE="${code}"
            SYSTEM=0
            DROPPEN_USER=alex
            DROPPEN_NO_OPEN="${noOpen}"
            DISPLAY=:0
            check_platform() { :; }
            choose_service() { :; }
            find_others() { OTHERS=""; CONFLICT=""; }
            resolve_version() { :; }
            download_and_verify() { NEW="$BIN"; }
            choose_port() { PORT=8700; }
            write_marker() { :; }
            has_tty() { return 0; }
            run_user_add_tty() { return 0; }
            run_bin() {
              case "$1 $2" in
                "user list")
                  if [ "${fresh ? 1 : 0}" = 1 ]; then printf 'no accounts\\n'; else printf 'username\\tcreated\\nalex\\t2026-01-01\\n'; fi ;;
                "agent status") printf 'instance default: not enrolled\\n' ;;
                *) return 0 ;;
              esac
            }
            enroll() { ENROLLED=""; ENROLLED_NOW=""; }
            install_binary() { :; }
            link_command() { :; }
            service_write() { :; }
            service_start() { :; }
            wait_healthy() { :; }
            linger_note() { :; }
            report_others() { :; }
            do_install >/dev/null
          `,
          "sh",
          libraryOfRepo(),
        ],
        { env: { PATH: `${fakeBin}:${process.env.PATH}`, HOME: home }, encoding: "utf8" },
      );
      return existsSync(openedFile) ? readFileSync(openedFile, "utf8").trim() : "";
    };

    assert.equal(runDoInstall({ os: "macos", fresh: true }), "open:http://127.0.0.1:8700/login?user=%22alex%22");
    assert.equal(runDoInstall({ os: "linux", fresh: true }), "xdg-open:http://127.0.0.1:8700/login?user=%22alex%22");
    assert.equal(runDoInstall({ os: "macos", fresh: false }), "open:http://127.0.0.1:8700/");
    assert.equal(runDoInstall({ os: "linux", fresh: false }), "xdg-open:http://127.0.0.1:8700/");
    assert.equal(runDoInstall({ os: "linux", fresh: true, noOpen: "1" }), "", "DROPPEN_NO_OPEN=1 skips browser");
    assert.equal(runDoInstall({ os: "macos", fresh: true, code: "ABC-123" }), "", "--code skips browser");
  });
});

describe("install.sh uninstall purge hint (shared instances safety)", () => {
  const hashFiles = (paths) => Object.fromEntries(paths.map((p) => [p, sha256(readFileSync(p))]));

  const extractPurgeCommands = (stdout) =>
    stdout
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.startsWith("rm -rf "));

  const makeInstalledHome = (prefix, { os = "linux", service = "none", label = "droppen", xdgState = null } = {}) => {
    const home = mkdtempSync(join(root, prefix));
    const dataDir = join(home, ".local/share/remote-hand");
    const cfgDir = join(home, ".config/remote-hand");
    const defDir = join(dataDir, "instances/default");
    const binDir = join(dataDir, "bin");
    const logDir = os === "macos" ? join(home, "Library/Logs/Droppen/server") : join(xdgState ?? join(home, ".local/state"), "droppen");
    const oldLogDir = os === "macos" ? join(home, "Library/Logs/remote-hand") : join(xdgState ?? join(home, ".local/state"), "remote-hand");
    mkdirSync(defDir, { recursive: true });
    mkdirSync(binDir, { recursive: true });
    mkdirSync(cfgDir, { recursive: true });
    mkdirSync(logDir, { recursive: true });
    mkdirSync(oldLogDir, { recursive: true });
    writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
    writeFileSync(join(defDir, "state.db"), "default-instance-db");
    writeFileSync(join(defDir, "agent-key"), "default-secret-key");
    writeFileSync(join(cfgDir, "state.db"), "shared-machine-state");
    writeFileSync(
      join(cfgDir, "droppen-install.env"),
      `label=${label}\nservice=${service}\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n`,
    );
    writeFileSync(join(logDir, "default.log"), "default-new-log\n");
    writeFileSync(join(oldLogDir, "default.log"), "default-old-log\n");
    return { home, dataDir, cfgDir, defDir, logDir, oldLogDir };
  };

  const runUninstall = (
    home,
    {
      os = "linux",
      env = {},
      shell = "sh",
      shellArgs = [],
      appsDir = null,
      systemUnitDir = null,
      me = null,
      instance = null,
      stubFindOthers = true,
      conflict = "",
      others = "",
      extraSetup = "",
    } = {},
  ) => {
    const emptyApps = appsDir ?? mkdtempSync(join(root, "empty-apps-"));
    const emptySysUnits = systemUnitDir ?? mkdtempSync(join(root, "empty-sysunits-"));
    const findOthersBlock = stubFindOthers
      ? `find_others() { OTHERS=${JSON.stringify(others)}; CONFLICT=${JSON.stringify(conflict)}; }`
      : "";
    return execFileSync(
      shell,
      [
        ...shellArgs,
        "-c",
        `
          . "$1"
          set_paths
          OS="${os}"
          APPS_DIR="$2"
          SYSTEM_UNIT_DIR="$3"
          ${me ? `ME="${me}"` : ""}
          ${instance !== null ? `INSTANCE="${instance}"` : ""}
          log_dirs
          if [ "$OS" = macos ]; then
            LABEL=app.droppen.server
            PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
          else
            USER_UNIT_DIR="\${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
          fi
          check_platform() { :; }
          ${findOthersBlock}
          service_stop() { :; }
          stop_instance_shims() { :; }
          stop_instance_code_servers() { :; }
          ${extraSetup}
          do_uninstall
        `,
        shell,
        libraryOfRepo(),
        emptyApps,
        emptySysUnits,
      ],
      {
        env: { PATH: process.env.PATH, HOME: home, LANG: "en_US.UTF-8", ...env },
        encoding: "utf8",
      },
    );
  };

  test("no other instances: prints full purge command with future desktop-app note and executing it deletes all four folders", () => {
    for (const [os, service, label] of [
      ["linux", "none", "droppen"],
      ["linux", "systemd-system", "droppen-alice"],
      ["macos", "launchd", "app.droppen.server"],
    ]) {
      const { home, dataDir, cfgDir, logDir, oldLogDir } = makeInstalledHome(`purge-alone-${os}-`, { os, service, label });
      const out = runUninstall(home, { os });
      assert.doesNotMatch(out, CJK, `${os}/${service}: no CJK under en_US.UTF-8`);
      assert.match(out, /do not use this command if you install the desktop app later/i, `${os}/${service}: future desktop-app warning`);
      const cmds = extractPurgeCommands(out);
      assert.equal(cmds.length, 1, `${os}/${service}: exactly one rm -rf command`);
      const cmd = cmds[0];
      assert.ok(cmd.includes(dataDir) && cmd.includes(cfgDir) && cmd.includes(logDir) && cmd.includes(oldLogDir), `${os}/${service}: full purge command: ${cmd}`);
      assert.doesNotMatch(cmd, /instances\/default/, `${os}/${service}: full purge targets root folders`);

      execFileSync("sh", ["-c", cmd], { env: { PATH: process.env.PATH, HOME: home } });
      assert.equal(existsSync(dataDir), false, "DATA_DIR removed");
      assert.equal(existsSync(cfgDir), false, "CONFIG_DIR removed");
      assert.equal(existsSync(logDir), false, "LOG_DIR removed");
      assert.equal(existsSync(oldLogDir), false, "OLD_LOG_DIR removed");
    }

    // zh_CN locale also shows the future desktop-app warning.
    const zh = makeInstalledHome("purge-alone-zh-");
    const zhOut = runUninstall(zh.home, { env: { LANG: "zh_CN.UTF-8" } });
    assert.match(zhOut, /以后如果装了桌面应用，就别再用这条命令/);
  });

  test("desktop app instance present: warns, lists what stays, deletes default + initial-password + default logs, and preserves every byte of desktop app & shared data", () => {
    for (const [locale, expectZh] of [
      [{ LANG: "en_US.UTF-8" }, false],
      [{ LANG: "zh_CN.UTF-8" }, true],
    ]) {
      const { home, dataDir, cfgDir, defDir, logDir, oldLogDir } = makeInstalledHome("purge-desktop-");
      const appDir = join(dataDir, "instances/droppen-app");
      const accountsDir = join(dataDir, "accounts");
      const uploadsDir = join(dataDir, "uploads");
      const apiChatsDir = join(dataDir, "api-chats");
      for (const d of [appDir, accountsDir, uploadsDir, apiChatsDir]) mkdirSync(d, { recursive: true });
      const initPw = join(cfgDir, "initial-password");
      writeFileSync(initPw, "user: test\npassword: secret\n");
      const preserved = [
        join(appDir, "droppen-app.json"),
        join(appDir, "state.db"),
        join(appDir, "agent-key"),
        join(accountsDir, "acct.json"),
        join(uploadsDir, "photo.bin"),
        join(apiChatsDir, "chat-1.json"),
        join(cfgDir, "state.db"),
        join(cfgDir, "droppen-install.env"),
      ];
      writeFileSync(preserved[0], '{"createdBy":"app.droppen.desktop"}');
      writeFileSync(preserved[1], "desktop-app-sessions-binary-\x00\x01\x02");
      writeFileSync(preserved[2], "desktop-app-device-key-exact-bytes");
      writeFileSync(preserved[3], '{"provider":"anthropic"}');
      writeFileSync(preserved[4], "attachment-bytes-12345");
      writeFileSync(preserved[5], '{"messages":["hello"]}');
      const out = runUninstall(home, { env: locale });
      // `do_uninstall` rewrites droppen-install.env (clearing service=); hash
      // everything right before running the printed rm -rf command so we verify
      // executing the command touches zero bytes outside default's own files.
      const before = hashFiles(preserved);
      if (expectZh) {
        assert.match(out, /别的 Droppen（例如桌面应用）/);
        assert.match(out, /AI 账号.*密钥.*uploads.*api-chats.*droppen-install\.env/);
      } else {
        assert.doesNotMatch(out, CJK);
      }
      assert.match(out, /Another Droppen \(such as the desktop app\) shares these folders/);
      assert.match(out, /AI accounts and their keys[\s\S]*uploads[\s\S]*api-chats[\s\S]*droppen-install\.env/);
      assert.match(out, /To remove an AI account, delete it in your other Droppen/);
      const cmds = extractPurgeCommands(out);
      assert.equal(cmds.length, 1, "only the single-instance rm -rf command is printed");
      const cmd = cmds[0];
      assert.ok(cmd.includes(defDir), `command targets instances/default: ${cmd}`);
      assert.ok(cmd.includes(initPw), `command includes server-only initial-password: ${cmd}`);
      assert.ok(cmd.includes(join(logDir, "default.log")), `command includes default.log: ${cmd}`);
      assert.ok(cmd.includes(join(oldLogDir, "default.log")), `command includes old default.log: ${cmd}`);
      assert.ok(!cmd.includes(`'${cfgDir}'`), `command must not delete CONFIG_DIR: ${cmd}`);
      assert.ok(!cmd.includes(`'${logDir}'`), `command must not delete LOG_DIR: ${cmd}`);
      assert.ok(!cmd.includes(`'${oldLogDir}'`), `command must not delete OLD_LOG_DIR: ${cmd}`);

      execFileSync("sh", ["-c", cmd], { env: { PATH: process.env.PATH, HOME: home } });
      assert.equal(existsSync(defDir), false, "instances/default removed");
      assert.equal(existsSync(initPw), false, "initial-password removed");
      assert.equal(existsSync(join(logDir, "default.log")), false, "default.log removed");
      assert.equal(existsSync(join(oldLogDir, "default.log")), false, "old default.log removed");
      assert.deepEqual(hashFiles(preserved), before, "desktop app instance, shared folders, state.db, and droppen-install.env untouched byte-for-byte");
    }
  });

  test("desktop app footprint without instances/droppen-app still triggers single-instance purge (Linux XDG and macOS /Applications)", () => {
    // Linux: desktop app support dir under custom XDG_DATA_HOME
    const xdgBase = mkdtempSync(join(root, "purge-xdg-app-"));
    const linux = makeInstalledHome("purge-linux-app-foot-", { xdgState: join(xdgBase, "state") });
    const linuxAppSupport = join(xdgBase, "data/app.droppen.desktop");
    mkdirSync(linuxAppSupport, { recursive: true });
    const linuxCanary = join(linux.cfgDir, "state.db");
    const linuxBefore = hashFiles([linuxCanary]);
    const linuxOut = runUninstall(linux.home, {
      os: "linux",
      env: { XDG_DATA_HOME: join(xdgBase, "data"), XDG_STATE_HOME: join(xdgBase, "state"), XDG_CONFIG_HOME: join(xdgBase, "config") },
    });
    const linuxCmds = extractPurgeCommands(linuxOut);
    assert.equal(linuxCmds.length, 1);
    assert.ok(linuxCmds[0].includes(linux.defDir) && !linuxCmds[0].includes(`'${linux.cfgDir}'`), linuxCmds[0]);
    execFileSync("sh", ["-c", linuxCmds[0]], { env: { PATH: process.env.PATH, HOME: linux.home } });
    assert.equal(existsSync(linux.defDir), false);
    assert.deepEqual(hashFiles([linuxCanary]), linuxBefore);

    // macOS: desktop app log under ~/Library/Logs/Droppen/desktop.log
    const mac = makeInstalledHome("purge-mac-app-foot-", { os: "macos", service: "launchd", label: "app.droppen.server" });
    const macDesktopLog = join(mac.home, "Library/Logs/Droppen/desktop.log");
    writeFileSync(macDesktopLog, "desktop app started\n");
    const macBefore = hashFiles([macDesktopLog, join(mac.cfgDir, "state.db")]);
    const macOut = runUninstall(mac.home, { os: "macos" });
    const macCmds = extractPurgeCommands(macOut);
    assert.equal(macCmds.length, 1);
    assert.ok(macCmds[0].includes(mac.defDir) && !macCmds[0].includes(`'${mac.cfgDir}'`), macCmds[0]);
    execFileSync("sh", ["-c", macCmds[0]], { env: { PATH: process.env.PATH, HOME: mac.home } });
    assert.equal(existsSync(mac.defDir), false);
    assert.deepEqual(hashFiles([macDesktopLog, join(mac.cfgDir, "state.db")]), macBefore);

    // macOS: /Applications/Droppen.app installed even if never opened yet (MEDIUM-4)
    const macApps = mkdtempSync(join(root, "purge-mac-apps-"));
    mkdirSync(join(macApps, "Droppen.app"), { recursive: true });
    const mac2 = makeInstalledHome("purge-mac-app-bundle-", { os: "macos", service: "launchd", label: "app.droppen.server" });
    const mac2Canary = join(mac2.cfgDir, "state.db");
    const mac2Before = hashFiles([mac2Canary]);
    const mac2Out = runUninstall(mac2.home, { os: "macos", appsDir: macApps });
    const mac2Cmds = extractPurgeCommands(mac2Out);
    assert.equal(mac2Cmds.length, 1);
    assert.ok(mac2Cmds[0].includes(mac2.defDir) && !mac2Cmds[0].includes(`'${mac2.cfgDir}'`), mac2Cmds[0]);
    execFileSync("sh", ["-c", mac2Cmds[0]], { env: { PATH: process.env.PATH, HOME: mac2.home } });
    assert.equal(existsSync(mac2.defDir), false);
    assert.deepEqual(hashFiles([mac2Canary]), mac2Before);
  });

  test("another --instance directory present: prints single-instance command and preserves every byte of sibling instance", () => {
    const { home, dataDir, cfgDir, defDir, logDir, oldLogDir } = makeInstalledHome("purge-other-inst-");
    const workDir = join(dataDir, "instances/work");
    mkdirSync(workDir, { recursive: true });
    const workState = join(workDir, "state.db");
    const workKey = join(workDir, "agent-key");
    const workLog = join(logDir, "work.log");
    const workOldLog = join(oldLogDir, "work.log");
    writeFileSync(workState, "work-instance-state-bytes");
    writeFileSync(workKey, "work-instance-key-bytes");
    writeFileSync(workLog, "work-new-log\n");
    writeFileSync(workOldLog, "work-old-log\n");
    const preserved = [workState, workKey, join(cfgDir, "state.db"), workLog, workOldLog];
    const before = hashFiles(preserved);

    const out = runUninstall(home);
    assert.match(out, /Another Droppen \(such as the desktop app\) shares these folders/);
    const cmds = extractPurgeCommands(out);
    assert.equal(cmds.length, 1);
    assert.ok(cmds[0].includes(defDir) && !cmds[0].includes(`'${cfgDir}'`), cmds[0]);

    execFileSync("sh", ["-c", cmds[0]], { env: { PATH: process.env.PATH, HOME: home } });
    assert.equal(existsSync(defDir), false, "instances/default removed");
    assert.deepEqual(hashFiles(preserved), before, "sibling instance, shared config, and sibling logs untouched byte-for-byte");
  });

  test("unreadable instances directory fails safe to single-instance purge (never prints full-folder rm -rf)", (t) => {
    // Non-directory `instances` fails safe even as root.
    const bad = makeInstalledHome("purge-bad-inst-");
    rmSync(join(bad.dataDir, "instances"), { recursive: true, force: true });
    writeFileSync(join(bad.dataDir, "instances"), "not-a-directory");
    const badOut = runUninstall(bad.home);
    assert.match(badOut, /Could not check whether another Droppen/);
    const badCmds = extractPurgeCommands(badOut);
    assert.equal(badCmds.length, 1);
    assert.ok(badCmds[0].includes(bad.defDir) && !badCmds[0].includes(`'${bad.cfgDir}'`), badCmds[0]);

    if (typeof process.getuid === "function" && process.getuid() === 0) {
      t.skip("chmod 000 permission denial requires a non-root user");
      return;
    }

    const { home, dataDir, cfgDir, defDir } = makeInstalledHome("purge-unreadable-");
    const appDir = join(dataDir, "instances/droppen-app");
    mkdirSync(appDir, { recursive: true });
    const appFile = join(appDir, "key.bin");
    writeFileSync(appFile, "must-survive-unreadable-check");
    const before = hashFiles([appFile, join(cfgDir, "state.db")]);
    const instRoot = join(dataDir, "instances");
    chmodSync(instRoot, 0o000);
    let out;
    try {
      out = runUninstall(home, { env: { LANG: "zh_CN.UTF-8" } });
    } finally {
      chmodSync(instRoot, 0o700);
    }
    assert.match(out, /Could not check whether another Droppen/);
    assert.match(out, /无法确认这台电脑上是否还有别的 Droppen/);
    const cmds = extractPurgeCommands(out);
    assert.equal(cmds.length, 1);
    assert.ok(cmds[0].includes(defDir) && !cmds[0].includes(`'${cfgDir}'`), cmds[0]);

    execFileSync("sh", ["-c", cmds[0]], { env: { PATH: process.env.PATH, HOME: home } });
    assert.equal(existsSync(defDir), false, "instances/default removed");
    assert.deepEqual(hashFiles([appFile, join(cfgDir, "state.db")]), before, "unreadable sibling instance untouched byte-for-byte");
  });

  test("paths with spaces, single quotes, $HOME, and custom XDG_STATE_HOME quote identically under sh (dash) and bash --posix (HIGH-1)", () => {
    for (const [shellName, shell, shellArgs] of [
      ["sh", "sh", []],
      ["bash --posix", "bash", ["--posix"]],
    ]) {
      const outer = mkdtempSync(join(root, "purge-special-"));
      // Neighboring directory `bob` beside `bob' old` proves broken quote
      // escaping can never split `bob' old` into `bob` and delete the neighbor.
      const neighborDir = join(outer, "bob");
      const neighborFile = join(neighborDir, "precious.txt");
      mkdirSync(neighborDir, { recursive: true });
      writeFileSync(neighborFile, "neighbor-must-never-be-touched");

      const spacedHome = join(outer, "bob' old $HOME");
      const spacedState = join(outer, 'o\'brien "state"');
      mkdirSync(spacedHome, { recursive: true });
      mkdirSync(spacedState, { recursive: true });

      const dataDir = join(spacedHome, ".local/share/remote-hand");
      const cfgDir = join(spacedHome, ".config/remote-hand");
      const defDir = join(dataDir, "instances/default");
      const appDir = join(dataDir, "instances/droppen-app");
      const binDir = join(dataDir, "bin");
      const logDir = join(spacedState, "droppen");
      const oldLogDir = join(spacedState, "remote-hand");
      for (const d of [defDir, appDir, binDir, cfgDir, logDir, oldLogDir]) mkdirSync(d, { recursive: true });
      writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
      writeFileSync(join(defDir, "state.db"), "default-db");
      writeFileSync(join(appDir, "state.db"), "desktop-db-with-quotes");
      writeFileSync(join(cfgDir, "state.db"), "cfg-db");
      writeFileSync(
        join(cfgDir, "droppen-install.env"),
        "label=droppen-alice\nservice=systemd-system\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n",
      );
      writeFileSync(join(logDir, "default.log"), "new-log\n");
      writeFileSync(join(oldLogDir, "default.log"), "old-log\n");

      // 1. With desktop app present: single-instance quoted command removes only default's files.
      const preserved = [join(appDir, "state.db"), join(cfgDir, "state.db"), neighborFile];
      const before = hashFiles(preserved);
      const sharedOut = runUninstall(spacedHome, { shell, shellArgs, env: { XDG_STATE_HOME: spacedState } });
      const sharedCmds = extractPurgeCommands(sharedOut);
      assert.equal(sharedCmds.length, 1, `${shellName} shared: one command`);
      execFileSync(shell, [...shellArgs, "-c", sharedCmds[0]], { env: { PATH: process.env.PATH, HOME: spacedHome } });
      assert.equal(existsSync(defDir), false, `${shellName}: quoted instances/default removed`);
      assert.deepEqual(hashFiles(preserved), before, `${shellName}: desktop app, config, and neighbor untouched`);

      // 2. Without other instances: full purge command removes spaced+quoted dirs without touching `bob`.
      rmSync(appDir, { recursive: true, force: true });
      mkdirSync(defDir, { recursive: true });
      mkdirSync(binDir, { recursive: true });
      writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
      writeFileSync(
        join(cfgDir, "droppen-install.env"),
        "label=droppen-alice\nservice=systemd-system\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n",
      );
      const neighborBefore = hashFiles([neighborFile]);
      const soloOut = runUninstall(spacedHome, { shell, shellArgs, env: { XDG_STATE_HOME: spacedState } });
      const soloCmds = extractPurgeCommands(soloOut);
      assert.equal(soloCmds.length, 1, `${shellName} solo: one command`);
      execFileSync(shell, [...shellArgs, "-c", soloCmds[0]], { env: { PATH: process.env.PATH, HOME: spacedHome } });
      assert.equal(existsSync(dataDir), false, `${shellName}: DATA_DIR removed`);
      assert.equal(existsSync(cfgDir), false, `${shellName}: CONFIG_DIR removed`);
      assert.equal(existsSync(logDir), false, `${shellName}: XDG LOG_DIR removed`);
      assert.equal(existsSync(oldLogDir), false, `${shellName}: XDG OLD_LOG_DIR removed`);
      assert.deepEqual(hashFiles([neighborFile]), neighborBefore, `${shellName}: neighbor dir bob untouched`);
    }
  });

  test("another running Droppen server process (custom DROPPEN_DATA_DIR) or broken ps triggers single-instance purge (HIGH-2, LOW-4)", () => {
    // 1. Live sibling `remote-hand-server up -- serve` running with data elsewhere.
    const { home, cfgDir, defDir } = makeInstalledHome("purge-live-proc-");
    const fakeBinDir = mkdtempSync(join(root, "fake-srv-dir with space-"));
    const fakeSrv = join(fakeBinDir, "remote-hand-server");
    writeFileSync(fakeSrv, "#!/bin/sh\nsleep 30\n");
    chmodSync(fakeSrv, 0o755);
    const child = spawn(fakeSrv, ["up", "--", "serve"], { stdio: "ignore" });
    try {
      const cfgDb = join(cfgDir, "state.db");
      const before = hashFiles([cfgDb]);
      const out = runUninstall(home);
      assert.match(out, /Another Droppen \(such as the desktop app\) shares these folders/);
      const cmds = extractPurgeCommands(out);
      assert.equal(cmds.length, 1);
      assert.ok(cmds[0].includes(defDir) && !cmds[0].includes(`'${cfgDir}'`), cmds[0]);
      execFileSync("sh", ["-c", cmds[0]], { env: { PATH: process.env.PATH, HOME: home } });
      assert.equal(existsSync(defDir), false, "instances/default removed");
      assert.deepEqual(hashFiles([cfgDb]), before, "shared config state.db preserved while sibling server runs");
    } finally {
      child.kill("SIGKILL");
    }

    // 2. Broken `ps` fails safe to unknown -> single-instance purge only.
    const psFail = makeInstalledHome("purge-broken-ps-");
    const badPsBin = mkdtempSync(join(root, "bad-ps-"));
    writeFileSync(join(badPsBin, "ps"), "#!/bin/sh\nexit 1\n");
    chmodSync(join(badPsBin, "ps"), 0o755);
    const psOut = runUninstall(psFail.home, { env: { PATH: `${badPsBin}:${process.env.PATH}` } });
    assert.match(psOut, /Could not check whether another Droppen/);
    const psCmds = extractPurgeCommands(psOut);
    assert.equal(psCmds.length, 1);
    assert.ok(psCmds[0].includes(psFail.defDir) && !psCmds[0].includes(`'${psFail.cfgDir}'`), psCmds[0]);
  });

  test("other instance log in OLD_LOG_DIR or LOG_DIR triggers single-instance purge (HIGH-2), while non-log file skips that log dir with notice (LOW-2)", () => {
    // 1. Foreign `work.log` in OLD_LOG_DIR => treated as another instance (data & config preserved too!).
    const { home, cfgDir, defDir, oldLogDir } = makeInstalledHome("purge-other-log-");
    const otherOldLog = join(oldLogDir, "work.log");
    writeFileSync(otherOldLog, "other-instance-old-log-bytes\n");
    const preserved = [otherOldLog, join(cfgDir, "state.db")];
    const before = hashFiles(preserved);

    const out = runUninstall(home);
    assert.match(out, /Another Droppen \(such as the desktop app\) shares these folders/);
    const cmds = extractPurgeCommands(out);
    assert.equal(cmds.length, 1);
    assert.ok(cmds[0].includes(defDir) && !cmds[0].includes(`'${cfgDir}'`) && !cmds[0].includes(`'${oldLogDir}'`), cmds[0]);
    execFileSync("sh", ["-c", cmds[0]], { env: { PATH: process.env.PATH, HOME: home } });
    assert.equal(existsSync(defDir), false, "instances/default removed");
    assert.deepEqual(hashFiles(preserved), before, "config and other instance log preserved byte-for-byte");

    // 2. Non-log file (e.g. notes.txt) in OLD_LOG_DIR with no other instances => solo purge omits OLD_LOG_DIR and tells user (LOW-2).
    const note = makeInstalledHome("purge-note-log-");
    const noteFile = join(note.oldLogDir, "notes.txt");
    writeFileSync(noteFile, "keep-my-notes\n");
    const noteBefore = hashFiles([noteFile]);
    const noteOut = runUninstall(note.home, { env: { LANG: "zh_CN.UTF-8" } });
    assert.match(noteOut, /left out/i);
    assert.match(noteOut, /未包含/);
    const noteCmds = extractPurgeCommands(noteOut);
    assert.equal(noteCmds.length, 1);
    assert.ok(noteCmds[0].includes(note.dataDir) && noteCmds[0].includes(note.cfgDir) && noteCmds[0].includes(note.logDir), noteCmds[0]);
    assert.ok(!noteCmds[0].includes(note.oldLogDir), `non-log OLD_LOG_DIR omitted: ${noteCmds[0]}`);
    execFileSync("sh", ["-c", noteCmds[0]], { env: { PATH: process.env.PATH, HOME: note.home } });
    assert.equal(existsSync(note.dataDir), false);
    assert.equal(existsSync(note.cfgDir), false);
    assert.deepEqual(hashFiles([noteFile]), noteBefore, "notes.txt in skipped OLD_LOG_DIR preserved byte-for-byte");
  });

  test("user systemd service under spaced HOME and same-user system service are detected, while another user's User=bob --system service is ignored (HIGH-2, MEDIUM-2, LOW-4)", () => {
    // 1. Spaced HOME with another user systemd service (no find_others stub!).
    const outer = mkdtempSync(join(root, "purge-svc-space-"));
    const spacedHome = join(outer, "alice space");
    mkdirSync(spacedHome, { recursive: true });
    const dataDir = join(spacedHome, ".local/share/remote-hand");
    const cfgDir = join(spacedHome, ".config/remote-hand");
    const defDir = join(dataDir, "instances/default");
    const binDir = join(dataDir, "bin");
    const userUnitDir = join(spacedHome, ".config/systemd/user");
    for (const d of [defDir, binDir, cfgDir, userUnitDir]) mkdirSync(d, { recursive: true });
    writeFileSync(join(binDir, "remote-hand-server"), "#!/bin/sh\n");
    writeFileSync(join(cfgDir, "state.db"), "alice-cfg");
    writeFileSync(
      join(cfgDir, "droppen-install.env"),
      "label=droppen\nservice=systemd-user\ninstance=default\nport=8700\nversion=v9.9.9\nrestart=\n",
    );
    writeFileSync(join(userUnitDir, "droppen-work.service"), "[Service]\nExecStart=/usr/local/bin/droppen up -- serve\n");
    const cfgBefore = hashFiles([join(cfgDir, "state.db")]);
    const svcOut = runUninstall(spacedHome, { stubFindOthers: false });
    assert.match(svcOut, /Another Droppen \(such as the desktop app\) shares these folders/);
    const svcCmds = extractPurgeCommands(svcOut);
    assert.equal(svcCmds.length, 1);
    assert.ok(svcCmds[0].includes(defDir) && !svcCmds[0].includes(`'${cfgDir}'`), svcCmds[0]);
    execFileSync("sh", ["-c", svcCmds[0]], { env: { PATH: process.env.PATH, HOME: spacedHome } });
    assert.equal(existsSync(defDir), false);
    assert.deepEqual(hashFiles([join(cfgDir, "state.db")]), cfgBefore);

    // 2. Another system user's unit (User=bob while ME=alice) is ignored -> full purge command (MEDIUM-2).
    const sysUnits = mkdtempSync(join(root, "purge-sysunits-"));
    writeFileSync(
      join(sysUnits, "droppen-bob.service"),
      "[Service]\nUser=bob\nExecStart=/home/bob/.local/share/remote-hand/bin/remote-hand-server up -- serve\n",
    );
    const alice = makeInstalledHome("purge-alice-solo-", { service: "systemd-system", label: "droppen-alice" });
    const bobOut = runUninstall(alice.home, { systemUnitDir: sysUnits, me: "alice", stubFindOthers: false });
    assert.doesNotMatch(bobOut, /Another Droppen \(such as the desktop app\) shares these folders/);
    const bobCmds = extractPurgeCommands(bobOut);
    assert.equal(bobCmds.length, 1);
    assert.ok(bobCmds[0].includes(alice.dataDir) && bobCmds[0].includes(alice.cfgDir), bobCmds[0]);

    // 3. Same user's second system unit (User=alice) IS detected -> single-instance purge.
    writeFileSync(
      join(sysUnits, "droppen-alice-work.service"),
      "[Service]\nUser=alice\nExecStart=/home/alice/bin/droppen up -- serve\n",
    );
    const alice2 = makeInstalledHome("purge-alice-two-", { service: "systemd-system", label: "droppen-alice" });
    const a2Before = hashFiles([join(alice2.cfgDir, "state.db")]);
    const a2Out = runUninstall(alice2.home, { systemUnitDir: sysUnits, me: "alice", stubFindOthers: false });
    assert.match(a2Out, /Another Droppen \(such as the desktop app\) shares these folders/);
    const a2Cmds = extractPurgeCommands(a2Out);
    assert.equal(a2Cmds.length, 1);
    assert.ok(a2Cmds[0].includes(alice2.defDir) && !a2Cmds[0].includes(`'${alice2.cfgDir}'`), a2Cmds[0]);
    execFileSync("sh", ["-c", a2Cmds[0]], { env: { PATH: process.env.PATH, HOME: alice2.home } });
    assert.equal(existsSync(alice2.defDir), false);
    assert.deepEqual(hashFiles([join(alice2.cfgDir, "state.db")]), a2Before);
  });

  test("CONFLICT (another service using the same binary/default instance) prints NO delete command (MEDIUM-3)", () => {
    for (const [locale, expectZh] of [
      [{ LANG: "en_US.UTF-8" }, false],
      [{ LANG: "zh_CN.UTF-8" }, true],
    ]) {
      const { home } = makeInstalledHome("purge-conflict-");
      const out = runUninstall(home, {
        env: locale,
        conflict: "/etc/systemd/system/custom-droppen.service runs remote-hand-server",
        others: "\n    custom-droppen.service (/etc/systemd/system/custom-droppen.service)",
      });
      assert.equal(extractPurgeCommands(out).length, 0, "must print NO rm -rf command when CONFLICT is set");
      assert.match(out, /no delete command is shown/i);
      if (expectZh) {
        assert.match(out, /不给出删除命令/);
      } else {
        assert.doesNotMatch(out, CJK);
      }
    }
  });

  test("Finder .DS_Store in instances/ is ignored (LOW-1) and empty/invalid INSTANCE prints no delete command (LOW-3)", () => {
    // 1. .DS_Store (regular file, not a directory) does not trigger shared-instance warning.
    const ds = makeInstalledHome("purge-dsstore-");
    writeFileSync(join(ds.dataDir, "instances/.DS_Store"), "finder-metadata");
    const dsOut = runUninstall(ds.home, { os: "macos", service: "launchd", label: "app.droppen.server" });
    assert.doesNotMatch(dsOut, /Another Droppen \(such as the desktop app\) shares these folders/);
    const dsCmds = extractPurgeCommands(dsOut);
    assert.equal(dsCmds.length, 1);
    assert.ok(dsCmds[0].includes(ds.dataDir) && dsCmds[0].includes(ds.cfgDir), dsCmds[0]);
    execFileSync("sh", ["-c", dsCmds[0]], { env: { PATH: process.env.PATH, HOME: ds.home } });
    assert.equal(existsSync(ds.dataDir), false);

    // 2. Empty INSTANCE never prints `rm -rf '.../instances/'` (LOW-3).
    const emptyInst = makeInstalledHome("purge-empty-inst-");
    mkdirSync(join(emptyInst.dataDir, "instances/droppen-app"), { recursive: true });
    const emptyOut = runUninstall(emptyInst.home, { instance: "", env: { LANG: "zh_CN.UTF-8" } });
    assert.equal(extractPurgeCommands(emptyOut).length, 0, "empty INSTANCE must print NO rm -rf command");
    assert.match(emptyOut, /Could not identify this server's instance folder safely/);
    assert.match(emptyOut, /无法安全确认这个服务器的实例目录/);
  });
});
