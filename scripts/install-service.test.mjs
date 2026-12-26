// Real-host service install and uninstall smoke tests for scripts/install.sh.
//
// WARNING: Unlike scripts/install.test.mjs (which uses a throwaway HOME and
// never installs a service), this test installs a REAL service into $HOME
// (systemd --user, systemd --system, or macOS launchd), opens a real terminal,
// uninstalls it, verifies zero leftover shims or child processes, and then
// removes the test data it created.
//
// Intended for ephemeral CI VMs only. Refuses to run (before entering cleanup)
// if any Droppen data, config, log directory, or service file already exists
// in $HOME, so a developer's real install can never be modified or deleted.
//
// Required environment variables (fails loudly if missing or invalid):
//   DROPPEN_REAL_SERVICE=systemd-user | systemd-system | launchd
//   DROPPEN_TEST_BIN=/abs/path/to/droppen-server

import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const INSTALL = fileURLToPath(new URL("./install.sh", import.meta.url));
const CJK = /[\u3000-\u9fff\uff00-\uffef]/;
const sha256 = (data) => createHash("sha256").update(data).digest("hex");

const MODE = process.env.DROPPEN_REAL_SERVICE || "";
const TEST_BIN = process.env.DROPPEN_TEST_BIN || "";

const ALLOWED_MODES = ["systemd-user", "systemd-system", "launchd"];
assert.ok(
  ALLOWED_MODES.includes(MODE),
  `DROPPEN_REAL_SERVICE must be one of ${ALLOWED_MODES.join(", ")} (got ${JSON.stringify(MODE)})`,
);
assert.ok(
  TEST_BIN && existsSync(TEST_BIN),
  `DROPPEN_TEST_BIN must point to an existing droppen-server binary (got ${JSON.stringify(TEST_BIN)})`,
);

if (MODE === "launchd") {
  assert.equal(process.platform, "darwin", "launchd smoke test requires macOS");
} else {
  assert.equal(process.platform, "linux", `${MODE} smoke test requires Linux`);
}

function findShims(inst) {
  const ps = execFileSync("ps", ["-ww", "-eo", "pid=,ppid=,args="], { encoding: "utf8" });
  return ps
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => (l.includes(" pty-shim ") || l.includes(" session-shim ")) && l.includes(`/instances/${inst}/`))
    .map((l) => Number(l.split(/\s+/)[0]));
}

function findChildren(parentPids) {
  if (parentPids.length === 0) return [];
  const ps = execFileSync("ps", ["-ww", "-eo", "pid=,ppid="], { encoding: "utf8" });
  return ps
    .split("\n")
    .map((l) => l.trim().split(/\s+/))
    .filter((a) => parentPids.includes(Number(a[1])))
    .map((a) => Number(a[0]));
}

function isLivePid(pid) {
  try {
    process.kill(pid, 0);
    const stat = execFileSync("ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).trim();
    return stat !== "" && !stat.startsWith("Z");
  } catch {
    return false;
  }
}

async function pollUntil(label, fn, timeoutMs = 10_000, intervalMs = 100) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    last = fn();
    if (last.ok) return last;
    await new Promise((r) => setTimeout(r, intervalMs));
  }
  assert.fail(`timed out after ${timeoutMs}ms waiting for ${label}: ${JSON.stringify(last)}`);
}

test(`real ${MODE} install, open terminal, and uninstall with zero leftover shims and data kept`, async () => {
  const home = process.env.HOME;
  assert.ok(home && home.startsWith("/"), "HOME must be an absolute path");

  const isMac = MODE === "launchd";
  const label = isMac
    ? "app.droppen.server.ci-smoke"
    : MODE === "systemd-system"
      ? "droppen-ci-sys-smoke"
      : "droppen-ci-user-smoke";
  const port = isMac ? 18743 : MODE === "systemd-system" ? 18742 : 18741;

  const dataDir = join(home, ".local/share/remote-hand");
  const cfgDir = join(home, ".config/remote-hand");
  const logDir = isMac
    ? join(home, "Library/Logs/Droppen/server")
    : join(process.env.XDG_STATE_HOME || join(home, ".local/state"), "droppen");
  const oldLogDir = isMac
    ? join(home, "Library/Logs/remote-hand")
    : join(process.env.XDG_STATE_HOME || join(home, ".local/state"), "remote-hand");
  const serviceFile = isMac
    ? join(home, `Library/LaunchAgents/${label}.plist`)
    : MODE === "systemd-system"
      ? `/etc/systemd/system/${label}.service`
      : join(process.env.XDG_CONFIG_HOME || join(home, ".config"), `systemd/user/${label}.service`);

  // Pre-flight guard OUTSIDE try/finally: refuse to touch or delete any
  // pre-existing Droppen installation or user data.
  for (const p of [dataDir, cfgDir, logDir, oldLogDir, serviceFile]) {
    assert.ok(
      !existsSync(p),
      `refusing to run destructive real-service test: ${p} already exists (clean ephemeral HOME required)`,
    );
  }

  const root = mkdtempSync(join(tmpdir(), `install-service-${MODE}-`));
  const served = join(root, "served");
  const ver = "v0.0.1";
  const osName = isMac ? "macos" : "linux";
  const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
  const tgz = `droppen-${ver}-${osName}-${arch}.tar.gz`;
  const pkgDir = join(root, "pkg");
  const relDir = join(served, "releases", "download", ver);
  mkdirSync(pkgDir, { recursive: true });
  mkdirSync(relDir, { recursive: true });
  writeFileSync(join(pkgDir, "droppen"), readFileSync(TEST_BIN));
  chmodSync(join(pkgDir, "droppen"), 0o755);
  execFileSync("tar", ["-czf", join(relDir, tgz), "-C", pkgDir, "droppen"]);
  const bytes = readFileSync(join(relDir, tgz));
  writeFileSync(join(relDir, "SHA256SUMS"), `${sha256(bytes)}  ./${tgz}\n`);

  const server = createServer((req, res) => {
    const reqPath = join(served, decodeURIComponent(new URL(req.url, "http://x").pathname));
    if (!reqPath.startsWith(served) || !existsSync(reqPath)) {
      res.writeHead(404).end("not found");
      return;
    }
    res.writeHead(200).end(readFileSync(reqPath));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}/releases`;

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
    DROPPEN_PORT: String(port),
  };

  let sesShim = null;
  let otherShim = null;
  let defCodeServer = null;
  let otherCodeServer = null;
  let userCodeServer = null;
  const domain = isMac ? `gui/${process.getuid()}` : "";

  try {
    const installArgs = MODE === "systemd-system" ? [INSTALL, "--system"] : [INSTALL];
    const installRes = await new Promise((resolve) => {
      execFile("sh", installArgs, { env }, (error, stdout, stderr) =>
        resolve({ code: error ? error.code : 0, stdout, stderr }),
      );
    });
    assert.equal(installRes.code, 0, `${installRes.stdout}\n${installRes.stderr}`);
    assert.doesNotMatch(installRes.stdout, CJK, "no CJK in English install output");

    if (MODE === "systemd-user") {
      assert.match(installRes.stdout, new RegExp(`systemd user service ${label}\\.service`));
      const active = execFileSync("systemctl", ["--user", "is-active", `${label}.service`], { env, encoding: "utf8" }).trim();
      assert.equal(active, "active");
    } else if (MODE === "systemd-system") {
      assert.match(installRes.stdout, new RegExp(`systemd service ${label}\\.service`));
      const active = execFileSync("systemctl", ["is-active", `${label}.service`], { env, encoding: "utf8" }).trim();
      assert.equal(active, "active");
      assert.ok(existsSync(serviceFile), "system unit file exists");
    } else {
      assert.match(installRes.stdout, new RegExp(`launchd ${label}, starts at login`));
      execFileSync("launchctl", ["print", `${domain}/${label}`], { env, stdio: "ignore" });
      assert.ok(existsSync(serviceFile), "launchd plist exists");
    }

    const pwFile = join(cfgDir, "initial-password");
    const pwText = readFileSync(pwFile, "utf8");
    const user = pwText.match(/^user:\s*(.+)$/m)?.[1]?.trim();
    const password = pwText.match(/^password:\s*(.+)$/m)?.[1]?.trim();
    assert.ok(user && password, `initial-password missing credentials:\n${pwText}`);

    const loginResp = await fetch(`http://127.0.0.1:${port}/api/auth/login`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ username: user, password }),
    });
    const loginText = await loginResp.text();
    assert.equal(loginResp.status, 200, loginText);
    const { token } = JSON.parse(loginText);
    assert.ok(token, "login returned bearer token");

    const termResp = await fetch(`http://127.0.0.1:${port}/api/terminals`, {
      method: "POST",
      headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
      body: JSON.stringify({}),
    });
    const termText = await termResp.text();
    assert.equal(termResp.status, 200, termText);

    // Also spawn a real session-shim for default and a real pty-shim for another instance.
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

    // Also spawn detached stub code-server instances: one for default (with child),
    // one for other-ci, and one user-owned code-server.
    const csStubDir = join(root, "cs-bin");
    const defAppDir = join(dataDir, "instances/default/apps/ci-vscode-1");
    const otherAppDir = join(dataDir, "instances/other-ci/apps/ci-vscode-2");
    const userAppDir = join(root, "user-vscode-data");
    for (const d of [csStubDir, defAppDir, otherAppDir, userAppDir]) mkdirSync(d, { recursive: true });
    const csStub = join(csStubDir, "code-server");
    const csChildPidFile = join(root, "cs-child.pid");
    writeFileSync(
      csStub,
      [
        "#!/bin/sh",
        'if [ -n "${CS_CHILD_PID_FILE:-}" ]; then sleep 120 & printf "%s\\n" "$!" > "$CS_CHILD_PID_FILE"; fi',
        "while :; do sleep 1; done",
      ].join("\n") + "\n",
    );
    chmodSync(csStub, 0o755);
    defCodeServer = spawn(
      csStub,
      ["--bind-addr", "127.0.0.1:18791", "--auth", "none", "--user-data-dir", defAppDir, home],
      { detached: true, stdio: "ignore", env: { ...env, CS_CHILD_PID_FILE: csChildPidFile } },
    );
    otherCodeServer = spawn(
      csStub,
      ["--bind-addr", "127.0.0.1:18792", "--auth", "none", "--user-data-dir", otherAppDir, home],
      { detached: true, stdio: "ignore", env },
    );
    userCodeServer = spawn(
      csStub,
      ["--bind-addr", "127.0.0.1:18793", "--auth", "none", "--user-data-dir", userAppDir, home],
      { detached: true, stdio: "ignore", env },
    );

    const before = await pollUntil("2 default shims, 1 other-ci shim, >=2 default children, and default code-server child", () => {
      const def = findShims("default");
      const oth = findShims("other-ci");
      const kids = findChildren(def);
      const csChild = existsSync(csChildPidFile) ? Number(readFileSync(csChildPidFile, "utf8").trim()) : 0;
      return {
        ok: def.length === 2 && oth.length === 1 && kids.length >= 2 && csChild > 1 && isLivePid(csChild),
        def,
        oth,
        kids,
        csChild,
      };
    });

    const uninstallRes = await new Promise((resolve) => {
      execFile("sh", [INSTALL, "--uninstall"], { env }, (error, stdout, stderr) =>
        resolve({ code: error ? error.code : 0, stdout, stderr }),
      );
    });
    assert.equal(uninstallRes.code, 0, `${uninstallRes.stdout}\n${uninstallRes.stderr}`);
    assert.doesNotMatch(uninstallRes.stdout, CJK, "no CJK in English uninstall output");
    assert.match(uninstallRes.stdout, /Stopping 1 terminal and 1 agent session from instance default\.\.\./);
    assert.match(uninstallRes.stdout, /Stopped 1 terminal and 1 agent session from instance default/);
    assert.match(uninstallRes.stdout, /Stopping 1 VS Code \(code-server\) instance from instance default\.\.\./);
    assert.match(uninstallRes.stdout, /Stopped 1 VS Code \(code-server\) instance from instance default/);

    if (MODE === "systemd-user") {
      let stillActive = false;
      try {
        execFileSync("systemctl", ["--user", "is-active", "--quiet", `${label}.service`], { env });
        stillActive = true;
      } catch {}
      assert.equal(stillActive, false, "systemd user service is stopped");
    } else if (MODE === "systemd-system") {
      let stillActive = false;
      try {
        execFileSync("systemctl", ["is-active", "--quiet", `${label}.service`], { env });
        stillActive = true;
      } catch {}
      assert.equal(stillActive, false, "systemd system service is stopped");
    } else {
      let stillLoaded = false;
      try {
        execFileSync("launchctl", ["print", `${domain}/${label}`], { env, stdio: "ignore" });
        stillLoaded = true;
      } catch {}
      assert.equal(stillLoaded, false, "launchd agent is unloaded");
    }

    assert.ok(!existsSync(serviceFile), `service file ${serviceFile} is removed`);
    assert.equal(findShims("default").length, 0, "no leftover shims for uninstalled default instance");
    for (const cpid of before.kids) {
      assert.equal(isLivePid(cpid), false, `shim child pid ${cpid} must not remain after uninstall`);
    }
    assert.equal(findShims("other-ci").length, 1, "other instance shim stays running");
    assert.equal(isLivePid(defCodeServer.pid), false, "default instance code-server must be stopped on uninstall");
    assert.equal(isLivePid(before.csChild), false, "default instance code-server child must be stopped on uninstall");
    assert.equal(isLivePid(otherCodeServer.pid), true, "other instance code-server must stay running");
    assert.equal(isLivePid(userCodeServer.pid), true, "user's own code-server must stay running");
    assert.ok(existsSync(join(dataDir, "instances/default")), "instance data is kept");
    assert.ok(existsSync(join(cfgDir, "droppen-install.env")), "install marker is kept");
    assert.ok(!existsSync(bin), "installed binary is removed");
  } finally {
    server.close();
    for (const p of [sesShim, otherShim, defCodeServer, otherCodeServer, userCodeServer]) {
      if (p?.pid && p.exitCode === null && p.signalCode === null) {
        const kids = findChildren([p.pid]);
        for (const k of kids) {
          try { process.kill(-k, "SIGKILL"); } catch {}
          try { process.kill(k, "SIGKILL"); } catch {}
        }
        try { process.kill(-p.pid, "SIGKILL"); } catch {}
        try { process.kill(p.pid, "SIGKILL"); } catch {}
      }
    }
    if (MODE === "systemd-user") {
      try { execFileSync("systemctl", ["--user", "disable", "--now", `${label}.service`], { env, stdio: "ignore" }); } catch {}
      rmSync(serviceFile, { force: true });
    } else if (MODE === "systemd-system") {
      try { execFileSync("sudo", ["systemctl", "disable", "--now", `${label}.service`], { env, stdio: "ignore" }); } catch {}
      try { execFileSync("sudo", ["rm", "-f", serviceFile], { env, stdio: "ignore" }); } catch {}
      try { execFileSync("sudo", ["systemctl", "daemon-reload"], { env, stdio: "ignore" }); } catch {}
    } else {
      try { execFileSync("launchctl", ["bootout", `${domain}/${label}`], { env, stdio: "ignore" }); } catch {}
      rmSync(serviceFile, { force: true });
    }
    rmSync(dataDir, { recursive: true, force: true });
    rmSync(cfgDir, { recursive: true, force: true });
    rmSync(logDir, { recursive: true, force: true });
    rmSync(root, { recursive: true, force: true });
  }
});
