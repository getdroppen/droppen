// Tests for scripts/publish-release.sh: `node --test scripts/publish-release.test.mjs`.
//
// The script runs against stand-ins: a `gh` that keeps a fake repository's
// releases in a JSON file and logs every call, a `curl` that serves its latest
// release's latest.json, an `xcrun` whose stapler accepts a file that says
// "stapled", and a manifest checker that refuses an archive that says
// "tampered". They come first on a PATH of their own, in an environment of its
// own (no real gh login, a repository that does not exist), and every test
// checks that `gh` and `curl` are the stand-ins before it runs anything:
// nothing here can reach GitHub.

import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import { dmgImage } from "./dmg-ticket.fixture.mjs";

const SCRIPT = process.env.PUBLISH_RELEASE_SCRIPT ?? fileURLToPath(new URL("./publish-release.sh", import.meta.url));
const REPO = "droppen-test/no-such-releases";
const sha256 = (data) => createHash("sha256").update(data).digest("hex");

// The stand-in gh: releases in $FAKE_GH_STATE (newest first), asset bytes
// under $FAKE_GH_FILES/<tag>/<name>, every call appended to $FAKE_GH_LOG.
// FAKE_GH_DROP names an asset that an upload silently loses.
const FAKE_GH = String.raw`
const fs = require("fs"), path = require("path");
const args = process.argv.slice(2);
const statePath = process.env.FAKE_GH_STATE, files = process.env.FAKE_GH_FILES;
fs.appendFileSync(process.env.FAKE_GH_LOG, JSON.stringify(args) + "\n");
const state = JSON.parse(fs.readFileSync(statePath, "utf8"));
const save = () => fs.writeFileSync(statePath, JSON.stringify(state, null, 2));
const fail = (msg) => { process.stderr.write(msg + "\n"); process.exit(1); };
const flag = (name) => { const i = args.indexOf(name); return i < 0 ? undefined : args[i + 1]; };
const repo = flag("--repo");
if (args[0] === "api") {
  const endpoint = args.find((a) => a.startsWith("repos/"));
  if (endpoint === "repos/" + process.env.REPO + "/releases") {
    if (!args.includes("--paginate") || !args.includes("--slurp")) fail("list without --paginate --slurp");
    const strip = (r) => ({ ...r, assets: r.assets.map(({ name, size, state }) => ({ name, size, state })) });
    process.stdout.write(JSON.stringify([state.releases.map(strip)]));
  } else if (endpoint === "repos/" + process.env.REPO + "/releases/latest") {
    if (process.env.FAKE_GH_LATEST_FAILS) fail(process.env.FAKE_GH_LATEST_FAILS);
    if (!state.latest) fail("gh: Not Found (HTTP 404)");
    process.stdout.write(args.includes("--jq") ? state.latest + "\n" : JSON.stringify({ tag_name: state.latest }));
  } else fail("unexpected api call " + endpoint);
  process.exit(0);
}
if (repo !== process.env.REPO) fail("wrong repo " + repo);
// A bundle is JSON here, written by attestation() below: the digest of the
// file, and the workflow and the ref it was attested by.
if (args[0] === "attestation" && args[1] === "verify") {
  const bundle = JSON.parse(fs.readFileSync(flag("--bundle"), "utf8"));
  const digest = require("crypto").createHash("sha256").update(fs.readFileSync(args[2])).digest("hex");
  if (!args.includes("--deny-self-hosted-runners")) fail("self-hosted runners are not denied");
  if (bundle.digest !== digest) fail("Error: verifying with issuer sigstore.dev");
  if (bundle.workflow !== flag("--signer-workflow")) fail("Error: expected another workflow");
  if (bundle.ref !== flag("--source-ref")) fail("Error: expected SourceRepositoryRef to be " + flag("--source-ref") + ", got " + bundle.ref);
  process.exit(0);
}
if (args[0] !== "release") fail("unexpected gh " + args.join(" "));
const tag = args[2];
const find = (t) => state.releases.find((r) => r.tag_name === t);
const positional = () => {
  const out = [];
  for (let i = 3; i < args.length; i++) {
    if (args[i].startsWith("--")) { if (!args[i].includes("=") && !["--draft", "--prerelease", "--latest", "--verify-tag"].includes(args[i])) i++; continue; }
    out.push(args[i]);
  }
  return out;
};
const attach = (release, paths) => {
  fs.mkdirSync(path.join(files, release.tag_name), { recursive: true });
  for (const p of paths) {
    const name = path.basename(p);
    if (name === process.env.FAKE_GH_DROP) continue;
    if (release.assets.some((a) => a.name === name)) fail("asset " + name + " already exists");
    fs.copyFileSync(p, path.join(files, release.tag_name, name));
    release.assets.push({ name, size: fs.statSync(p).size, state: "uploaded" });
  }
};
switch (args[1]) {
  case "download": {
    const release = find(tag);
    if (!release || release.draft) fail("release not found");
    const name = flag("--pattern");
    if (!release.assets.some((a) => a.name === name)) fail("no assets match the file pattern");
    fs.mkdirSync(flag("--dir"), { recursive: true });
    fs.copyFileSync(path.join(files, tag, name), path.join(flag("--dir"), name));
    break;
  }
  case "create": {
    if (find(tag)) fail("a release " + tag + " exists");
    const release = { tag_name: tag, draft: args.includes("--draft"), prerelease: args.includes("--prerelease"), assets: [] };
    if (!release.draft) state.latest = tag;
    state.releases.unshift(release);
    attach(release, positional());
    break;
  }
  case "upload": {
    const release = find(tag);
    if (!release) fail("release not found");
    attach(release, positional());
    break;
  }
  case "edit": {
    const release = find(tag);
    if (!release) fail("release not found");
    if (args.includes("--draft=false")) release.draft = false;
    if (args.includes("--latest")) state.latest = tag;
    break;
  }
  default: fail("unexpected gh release " + args[1]);
}
save();
`;

const FAKE_CURL = String.raw`
const fs = require("fs"), path = require("path");
const args = process.argv.slice(2);
const out = args[args.indexOf("-o") + 1], url = args[args.length - 1];
const state = JSON.parse(fs.readFileSync(process.env.FAKE_GH_STATE, "utf8"));
if (url !== "https://github.com/" + process.env.REPO + "/releases/latest/download/latest.json" || !state.latest) process.exit(22);
const file = path.join(process.env.FAKE_GH_FILES, state.latest, "latest.json");
const release = state.releases.find((r) => r.tag_name === state.latest);
if (!release.assets.some((a) => a.name === "latest.json")) process.exit(22);
if (process.env.FAKE_CURL_STALE) fs.writeFileSync(out, "{}");
else fs.copyFileSync(file, out);
`;

const FAKE_XCRUN = String.raw`
const fs = require("fs");
const [tool, verb, file] = process.argv.slice(2);
process.exit(tool === "stapler" && verb === "validate" && fs.readFileSync(file, "utf8").includes("stapled") ? 0 : 65);
`;

const FAKE_UNAME = String.raw`
process.stdout.write((process.env.FAKE_UNAME || "Darwin") + "\n");
`;

// The manifest checker's stand-in: the real one is tested in desktop/core.
const FAKE_MANIFEST_TOOL = String.raw`
const fs = require("fs");
const [command, file] = process.argv.slice(2);
const flag = (name) => process.argv[process.argv.indexOf(name) + 1];
fs.appendFileSync(process.env.FAKE_TOOL_LOG, JSON.stringify(process.argv.slice(2)) + "\n");
// key-id: an id that follows the key file's bytes.
if (command === "key-id") {
  const bytes = fs.readFileSync(flag("--pubkey"));
  console.log(require("crypto").createHash("sha256").update(bytes).digest("hex").slice(0, 16).toUpperCase());
  process.exit(0);
}
if (command !== "check" || !fs.existsSync(flag("--pubkey"))) process.exit(2);
const manifest = JSON.parse(fs.readFileSync(file, "utf8"));
if (fs.readFileSync(flag("--archive"), "utf8").includes("tampered")) {
  process.stderr.write("refused: the signature does not verify the archive with this key\n");
  process.exit(1);
}
// --linux <arch>=<AppImage>,<.sig>, as the real tool takes it: the manifest
// offers that AppImage, under its release name, with that .sig; an AppImage
// that says "tampered" does not verify.
for (const [i, arg] of process.argv.entries()) {
  if (arg !== "--linux") continue;
  const [arch, paths] = process.argv[i + 1].split("=");
  const [appimage, sig] = paths.split(",");
  const target = "linux-" + arch + "-appimage";
  const offered = manifest.platforms[target];
  if (require("path").basename(appimage) !== "Droppen-" + manifest.version + "-" + arch + ".AppImage" || !offered || offered.signature !== fs.readFileSync(sig, "utf8").trim()) {
    process.stderr.write("refused: " + target + ": not the AppImage the manifest offers\n");
    process.exit(1);
  }
  if (fs.readFileSync(appimage, "utf8").includes("tampered")) {
    process.stderr.write("refused: " + target + ": the signature does not verify the archive with this key\n");
    process.exit(1);
  }
}
console.log(file + ": Droppen " + manifest.version + " is fit to publish");
`;

function manifest(version) {
  const platform = { signature: `SIG-${version}`, url: `https://github.com/getdroppen/droppen/releases/download/v${version}/Droppen.app.tar.gz` };
  return `${JSON.stringify(
    {
      version,
      notes: `https://github.com/getdroppen/droppen/releases/tag/v${version}`,
      pub_date: "2026-10-20T08:00:00Z",
      platforms: { "darwin-aarch64": platform, "darwin-x86_64": platform },
    },
    null,
    2,
  )}\n`;
}

let root, env, fakes, stateFile, filesDir, logFile;

/** A release of the fake repository, its assets written under filesDir. */
function release(tag, assets, { draft = false, prerelease = false } = {}) {
  mkdirSync(join(filesDir, tag), { recursive: true });
  return {
    tag_name: tag,
    draft,
    prerelease,
    assets: Object.entries(assets).map(([name, content]) => {
      writeFileSync(join(filesDir, tag, name), content);
      return { name, size: Buffer.byteLength(content), state: "uploaded" };
    }),
  };
}

const SUMS = "SHA256SUMS";
const bundleOf = (tag) => `droppen-${tag}.sigstore.json`;
/** Puts `content` on release `r` as `name`, in the place of what was there. */
function put(r, name, content) {
  writeFileSync(join(filesDir, r.tag_name, name), content);
  r.assets = [...r.assets.filter((a) => a.name !== name), { name, size: Buffer.byteLength(content), state: "uploaded" }];
}
/** The attestation release.yml puts on the release of `tag`, of its SHA256SUMS. */
const attestation = (tag, sums, { ref = `refs/tags/${tag}`, workflow = `${REPO}/.github/workflows/release.yml` } = {}) =>
  JSON.stringify({ digest: sha256(sums), ref, workflow });

/** The releases as release.yml leaves them: each with its SHA256SUMS, attested. */
function setState(releases, latest) {
  for (const r of releases) {
    const listed = r.assets.map((a) => a.name).filter((name) => name !== SUMS && name !== bundleOf(r.tag_name));
    const sums = listed.map((name) => `${sha256(readFileSync(join(filesDir, r.tag_name, name)))}  ./${name}\n`).join("");
    put(r, SUMS, sums);
    put(r, bundleOf(r.tag_name), attestation(r.tag_name, sums));
  }
  writeFileSync(stateFile, JSON.stringify({ releases, latest }, null, 2));
}
const state = () => JSON.parse(readFileSync(stateFile, "utf8"));
/** release.yml's attestation of a release the script made. */
function attest(tag) {
  const s = state();
  put(s.releases.find((r) => r.tag_name === tag), bundleOf(tag), attestation(tag, readFileSync(join(filesDir, tag, SUMS))));
  writeFileSync(stateFile, JSON.stringify(s));
}
const calls = () =>
  existsSync(logFile)
    ? readFileSync(logFile, "utf8")
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
    : [];
const writes = () => calls().filter((c) => c[0] === "release" && ["create", "upload", "edit"].includes(c[1]));

/** release-public.sh's --out for `tag`. */
function serverDir(tag) {
  const dir = join(root, `server-${tag}`);
  mkdirSync(dir);
  const sums = [];
  for (const name of [`droppen-${tag}-macos-universal.tar.gz`]) {
    const content = `tarball ${name}`;
    writeFileSync(join(dir, name), content);
    sums.push(`${sha256(content)}  ./${name}`);
  }
  writeFileSync(join(dir, "SHA256SUMS"), `${sums.join("\n")}\n`);
  for (const name of ["NOTES.md", "LICENSE", "THIRD_PARTY_NOTICES", "web-manifest.json"]) writeFileSync(join(dir, name), `${name}\n`);
  return dir;
}

/** desktop/build.sh's --out after SIGNING.md, for x.y.z `version`. */
function desktopDir(version, { dmg = "stapled dmg", announced = version } = {}) {
  const dir = join(root, `desktop-${version}`);
  mkdirSync(join(dir, "updater"), { recursive: true });
  writeFileSync(join(dir, `Droppen-${version}.dmg`), dmg);
  writeFileSync(join(dir, "updater", "Droppen.app.tar.gz"), `archive ${version}`);
  writeFileSync(join(dir, "updater", "Droppen.app.tar.gz.sig"), `SIG-${announced}\n`);
  writeFileSync(join(dir, "updater", "latest.json"), manifest(announced));
  return dir;
}

const ARCHES = ["aarch64", "x86_64"];

/** latest.json of a release with the Linux app too: it offers the AppImages. */
function linuxManifest(version) {
  const json = JSON.parse(manifest(version));
  for (const arch of ARCHES) {
    json.platforms[`linux-${arch}-appimage`] = {
      signature: `SIG-${version}-${arch}`,
      url: `https://github.com/getdroppen/droppen/releases/download/v${version}/Droppen-${version}-${arch}.AppImage`,
    };
  }
  return `${JSON.stringify(json, null, 2)}\n`;
}

/** The Linux app's files of x.y.z `v` on a release, in the order they go up and are summed. */
const linuxNames = (v) => [
  `Droppen-${v}-aarch64.AppImage`,
  `Droppen-${v}-x86_64.AppImage`,
  `droppen_${v}_arm64.deb`,
  `droppen_${v}_amd64.deb`,
  "LIBRARIES-aarch64.txt",
  "LIBRARIES-x86_64.txt",
  `Droppen-${v}-linux-sources.tar`,
];
/** The same with each AppImage's signature after it: what --desktop-linux publishes. */
const linuxUpload = (v) => linuxNames(v).flatMap((name) => (name.endsWith(".AppImage") ? [name, `${name}.sig`] : [name]));

/** A tar archive of a library's source, as the sources tar is. */
function sourcesTar() {
  const dir = mkdtempSync(join(root, "sources-"));
  writeFileSync(join(dir, "webkit2gtk.tar.xz"), "a library's source");
  execFileSync("tar", ["-cf", "sources.tar", "webkit2gtk.tar.xz"], { cwd: dir, env: { ...process.env, COPYFILE_DISABLE: "1" } });
  return readFileSync(join(dir, "sources.tar"));
}

/** The Linux app's files of x.y.z `version` and the AppImages' signatures, by name. */
function linuxFiles(version) {
  const files = {};
  for (const name of linuxUpload(version)) {
    const arch = ARCHES.find((a) => name.includes(`-${a}.AppImage`));
    if (name.endsWith(".sig")) files[name] = `SIG-${version}-${arch}\n`;
    else if (name.endsWith("-linux-sources.tar")) files[name] = sourcesTar();
    else files[name] = `${name} of ${version}`;
  }
  return files;
}

/** The --desktop and --desktop-linux directories of a release of both apps. */
function bothApps(version) {
  const desktop = desktopDir(version);
  writeFileSync(join(desktop, "updater", "latest.json"), linuxManifest(version));
  const linux = join(root, `linux-${version}`);
  mkdirSync(linux);
  for (const [name, content] of Object.entries(linuxFiles(version))) writeFileSync(join(linux, name), content);
  return [desktop, linux];
}

/** Today, once v0.2.126 has shipped both apps and is the latest release. */
function withLinuxRelease({ omit = [] } = {}) {
  const assets = {
    "Droppen-0.2.126.dmg": "stapled dmg 0.2.126",
    "Droppen.app.tar.gz": "archive 0.2.126",
    "Droppen.app.tar.gz.sig": "SIG-0.2.126\n",
    ...linuxFiles("0.2.126"),
    "latest.json": linuxManifest("0.2.126"),
  };
  for (const name of omit) delete assets[name];
  setState([release("v0.2.126", assets), ...state().releases.filter((r) => r.tag_name !== "v0.2.126")], "v0.2.126");
}

function run(args) {
  return new Promise((resolve) => {
    execFile("bash", [SCRIPT, ...args], { env, cwd: root }, (error, stdout, stderr) =>
      resolve({ code: error ? error.code : 0, stdout, stderr }),
    );
  });
}

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "publish-release-test-"));
  fakes = join(root, "fakes");
  filesDir = join(root, "files");
  stateFile = join(root, "state.json");
  logFile = join(root, "gh.log");
  mkdirSync(fakes);
  mkdirSync(filesDir);
  mkdirSync(join(root, "home"));
  mkdirSync(join(root, "tmp"));
  // node itself, under its own name, so the script's `node` is this one.
  symlinkSync(process.execPath, join(fakes, "node"));
  for (const [name, source] of [
    ["gh", FAKE_GH],
    ["curl", FAKE_CURL],
    ["xcrun", FAKE_XCRUN],
    ["uname", FAKE_UNAME],
    ["droppen-update-manifest", FAKE_MANIFEST_TOOL],
  ]) {
    writeFileSync(join(fakes, name), `#!${process.execPath}\n${source}`);
    chmodSync(join(fakes, name), 0o755);
  }
  env = {
    PATH: `${fakes}:/usr/bin:/bin`,
    HOME: join(root, "home"),
    TMPDIR: join(root, "tmp"),
    GH_CONFIG_DIR: join(root, "home", "gh"),
    GH_TOKEN: "not-a-token",
    DROPPEN_RELEASE_REPO: REPO,
    REPO,
    DROPPEN_UPDATE_MANIFEST: join(fakes, "droppen-update-manifest"),
    DROPPEN_PUBLISH_RETRY_SECONDS: "0",
    FAKE_GH_STATE: stateFile,
    FAKE_GH_FILES: filesDir,
    FAKE_GH_LOG: logFile,
    FAKE_TOOL_LOG: join(root, "tool.log"),
  };
  // Never a real gh or curl.
  for (const tool of ["gh", "curl", "node", "uname", "xcrun"]) {
    const found = execFileSync("/bin/sh", ["-c", `command -v ${tool}`], { env }).toString().trim();
    assert.equal(found, join(fakes, tool), `${tool} must be the stand-in`);
  }
  // Today: v0.2.125 is the latest release and has the desktop app; v0.2.124 had none.
  setState(
    [
      release("v0.2.125", {
        "Droppen-0.2.125.dmg": "stapled dmg 0.2.125",
        "Droppen.app.tar.gz": "archive 0.2.125",
        "Droppen.app.tar.gz.sig": "SIG-0.2.125\n",
        "latest.json": manifest("0.2.125"),
      }),
      release("v0.2.124", { "Droppen-0.2.124.dmg": "dmg 0.2.124" }),
    ],
    "v0.2.125",
  );
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

describe("publishing a release", () => {
  test("off a Mac: the DMG a Mac accepted goes up, and a carried one with its ticket", async () => {
    env.FAKE_UNAME = "Linux";
    const dmg = dmgImage("dmg 0.2.126");
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126", { dmg }), "--notarised-dmg", sha256(dmg)]);
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /Droppen-0\.2\.126\.dmg is the file a Mac's stapler and Gatekeeper accepted/);
    assert.match(r.stdout, /its notarisation ticket names it \(cdhash [0-9a-f]{40}\)/);
    assert.deepEqual(readFileSync(join(filesDir, "v0.2.126", "Droppen-0.2.126.dmg")), dmg);
    assert.equal(state().latest, "v0.2.126");

    // A server-only release after it carries that DMG.
    attest("v0.2.126");
    const next = await run(["v0.2.127", "--server", serverDir("v0.2.127")]);
    assert.equal(next.code, 0, next.stderr);
    assert.ok(next.stdout.includes(`v0.2.126's Droppen-0.2.126.dmg is the file its SHA256SUMS lists (${sha256(dmg)})`), next.stdout);
    assert.match(next.stdout, /v0\.2\.126's SHA256SUMS is attested by release\.yml's run on v0\.2\.126/);
    assert.deepEqual(readFileSync(join(filesDir, "v0.2.127", "Droppen-0.2.126.dmg")), dmg);

    // And one after that, from there: v0.2.127's SHA256SUMS lists it too.
    attest("v0.2.127");
    const after = await run(["v0.2.128", "--server", serverDir("v0.2.128")]);
    assert.equal(after.code, 0, after.stderr);
    assert.deepEqual(readFileSync(join(filesDir, "v0.2.128", "Droppen-0.2.126.dmg")), dmg);
  });

  test("with the desktop app: a draft first, latest.json uploaded last and alone, then published as latest", async () => {
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126")]);
    assert.equal(r.code, 0, r.stderr);
    const w = writes();
    assert.deepEqual(
      w.map((c) => c.slice(0, 2)),
      [["release", "create"], ["release", "upload"], ["release", "upload"], ["release", "edit"]],
    );
    const [create, desktop, last, edit] = w;
    assert.ok(create.includes("--draft"), "created as a draft");
    assert.ok(!create.some((a) => a.endsWith("latest.json")), "no latest.json in the draft's first files");
    assert.ok(create.some((a) => a.endsWith("/SHA256SUMS")));
    assert.deepEqual(
      desktop.filter((a) => a.startsWith("/")).map((a) => a.split("/").pop()),
      ["Droppen-0.2.126.dmg", "Droppen.app.tar.gz", "Droppen.app.tar.gz.sig"],
    );
    assert.deepEqual(last.filter((a) => a.startsWith("/")).map((a) => a.split("/").pop()), ["latest.json"]);
    assert.ok(edit.includes("--draft=false") && edit.includes("--latest"));

    const s = state();
    assert.equal(s.latest, "v0.2.126");
    const published = s.releases.find((x) => x.tag_name === "v0.2.126");
    assert.equal(published.draft, false);
    assert.equal(published.assets.at(-1).name, "latest.json", "the last asset");
    assert.equal(readFileSync(join(filesDir, "v0.2.126", "latest.json"), "utf8"), manifest("0.2.126"));
    const sums = readFileSync(join(filesDir, "v0.2.126", "SHA256SUMS"), "utf8");
    for (const name of ["droppen-v0.2.126-macos-universal.tar.gz", "Droppen-0.2.126.dmg", "Droppen.app.tar.gz.sig", "latest.json"]) {
      assert.match(sums, new RegExp(`  \\./${name.replaceAll(".", "\\.")}\\n`));
    }
    assert.match(r.stdout, /v0\.2\.126 is the latest release and serves this latest\.json \(Droppen 0\.2\.126\)/);
  });

  test("without it: the latest release's latest.json is carried forward byte for byte, verified against its archive", async () => {
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126")]);
    assert.equal(r.code, 0, r.stderr);
    const downloads = calls().filter((c) => c[1] === "download");
    assert.deepEqual(
      downloads.map((c) => [c[2], c[c.indexOf("--pattern") + 1]]),
      ["latest.json", "Droppen.app.tar.gz", "Droppen-0.2.125.dmg", "SHA256SUMS", "droppen-v0.2.125.sigstore.json"].map((name) => ["v0.2.125", name]),
    );
    const w = writes();
    assert.deepEqual(
      w.map((c) => c[1]),
      ["create", "upload", "upload", "edit"],
    );
    // The download page's DMG first, then latest.json, last and alone.
    assert.deepEqual(w[1].filter((a) => a.startsWith("/")).map((a) => a.split("/").pop()), ["Droppen-0.2.125.dmg"]);
    assert.deepEqual(w[2].filter((a) => a.startsWith("/")).map((a) => a.split("/").pop()), ["latest.json"]);
    for (const name of ["latest.json", "Droppen-0.2.125.dmg"]) {
      assert.equal(readFileSync(join(filesDir, "v0.2.126", name), "utf8"), readFileSync(join(filesDir, "v0.2.125", name), "utf8"));
    }
    assert.equal(state().releases.find((x) => x.tag_name === "v0.2.126").assets.at(-1).name, "latest.json");
    assert.equal(state().latest, "v0.2.126");
    assert.match(r.stdout, /v0\.2\.125's latest\.json \(Droppen 0\.2\.125\) goes on v0\.2\.126 unchanged/);
  });

  test("an older manifest is carried from the release of the version it announces", async () => {
    // v0.2.126 was server-only and carried v0.2.125's manifest.
    const s = state();
    s.releases.unshift(release("v0.2.126", { "latest.json": manifest("0.2.125") }));
    setState(s.releases, "v0.2.126");
    const r = await run(["v0.2.127", "--server", serverDir("v0.2.127")]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(
      calls()
        .filter((c) => c[1] === "download")
        .map((c) => c[2]),
      ["v0.2.126", "v0.2.125"],
    );
    assert.match(r.stdout, /WARNING: v0\.2\.126 has no Droppen-<version>\.dmg/);
  });

  test("a dry run reads and checks everything, writes nothing, and prints the writes in order", async () => {
    const before = readFileSync(stateFile, "utf8");
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--dry-run"]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(writes(), []);
    assert.equal(readFileSync(stateFile, "utf8"), before);
    const planned = r.stdout.split("\n").filter((line) => line.startsWith("would run:"));
    assert.equal(planned.length, 4, r.stdout);
    assert.match(planned[0], /^would run: gh release create v0\.2\.126 .*--draft/);
    assert.match(planned[1], /^would run: gh release upload v0\.2\.126 .*\/Droppen-0\.2\.125\.dmg$/);
    assert.match(planned[2], /^would run: gh release upload v0\.2\.126 .*\/latest\.json$/);
    assert.match(planned[3], /^would run: gh release edit v0\.2\.126 .*--draft=false --latest$/);
    assert.match(r.stdout, /nothing was written/);
  });

  test("a prerelease is published as one: no latest.json, never the latest", async () => {
    const r = await run(["v0.2.126-rc.1", "--server", serverDir("v0.2.126-rc.1")]);
    assert.equal(r.code, 0, r.stderr);
    const w = writes();
    assert.deepEqual(
      w.map((c) => c[1]),
      ["create", "edit"],
    );
    assert.ok(w[0].includes("--draft") && w[0].includes("--prerelease"));
    assert.ok(w[1].includes("--latest=false"));
    assert.equal(state().latest, "v0.2.125");
    assert.ok(!existsSync(join(filesDir, "v0.2.126-rc.1", "latest.json")));
  });

  test("--no-manifest, before any release has latest.json: none, and the DMG carried forward", async () => {
    setState([release("v0.2.124", { "Droppen-0.2.124.dmg": "dmg 0.2.124, before notarisation" })], "v0.2.124");
    const r = await run(["v0.2.125", "--server", serverDir("v0.2.125"), "--no-manifest"]);
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /no latest\.json: no published release has had one yet/);
    const w = writes();
    assert.deepEqual(
      w.map((c) => c[1]),
      ["create", "upload", "edit"],
    );
    assert.deepEqual(w[1].filter((a) => a.startsWith("/")).map((a) => a.split("/").pop()), ["Droppen-0.2.124.dmg"]);
    assert.equal(state().latest, "v0.2.125");
    assert.ok(!state().releases[0].assets.some((a) => a.name === "latest.json"));
  });
});

describe("what it refuses, before writing anything", () => {
  /** Runs, and checks that it failed with `message` and wrote nothing. */
  async function refused(args, message) {
    const r = await run(args);
    assert.notEqual(r.code, 0, r.stdout);
    assert.match(r.stderr, message);
    assert.deepEqual(writes(), []);
    return r;
  }

  test("notes that announce this version's app, without the app", async () => {
    const dir = serverDir("v0.2.126");
    writeFileSync(join(dir, "NOTES.md"), "## Droppen App for macOS\n\n`Droppen-0.2.126.dmg` — the desktop app. From 0.2.126 on, the app updates itself.\n");
    await refused(["v0.2.126", "--server", dir], /NOTES\.md announces Droppen-0\.2\.126\.dmg, but there is no --desktop/);
    // With the app, the same notes go out.
    const r = await run(["v0.2.126", "--server", dir, "--desktop", desktopDir("0.2.126")]);
    assert.equal(r.code, 0, r.stderr);
    assert.equal(state().latest, "v0.2.126");
  });

  test("a server-only release whose notes name only an earlier app is not refused for it", async () => {
    const dir = serverDir("v0.2.126");
    writeFileSync(join(dir, "NOTES.md"), "A server fix. The app stays `Droppen-0.2.125.dmg`.\n");
    const r = await run(["v0.2.126", "--server", dir]);
    assert.equal(r.code, 0, r.stderr);
  });

  test("a latest release without latest.json, naming the newest release that has one", async () => {
    const s = state();
    s.releases.unshift(release("v0.2.126", { "droppen-v0.2.126-macos-universal.tar.gz": "x" }));
    setState(s.releases, "v0.2.126");
    await refused(["v0.2.127", "--server", serverDir("v0.2.127")], /v0\.2\.126 carries no latest\.json.*--manifest-from v0\.2\.125/s);
    // Carried from there when asked.
    const r = await run(["v0.2.127", "--server", join(root, "server-v0.2.127"), "--manifest-from", "v0.2.125"]);
    assert.equal(r.code, 0, r.stderr);
    assert.equal(state().latest, "v0.2.127");
  });

  test("--no-manifest once a release has latest.json", async () => {
    await refused(["v0.2.126", "--server", serverDir("v0.2.126"), "--no-manifest"], /--no-manifest, but v0\.2\.125 has a latest\.json/);
  });

  test("a version that is not newer than the latest release", async () => {
    await refused(["v0.2.123", "--server", serverDir("v0.2.123")], /v0\.2\.123 is not newer than the latest release, v0\.2\.125/);
    await refused(
      ["v0.2.123", "--server", join(root, "server-v0.2.123"), "--desktop", desktopDir("0.2.123")],
      /not newer than the latest release/,
    );
  });

  test("--manifest-from while the latest release has its own", async () => {
    await refused(["v0.2.126", "--server", serverDir("v0.2.126"), "--manifest-from", "v0.2.124"], /the latest release, v0\.2\.125, has a latest\.json/);
  });

  test("a carried DMG of another version than the manifest, or without its ticket (on a Mac)", async () => {
    const s = state();
    const v125 = s.releases.find((x) => x.tag_name === "v0.2.125");
    v125.assets = v125.assets.filter((a) => a.name !== "Droppen-0.2.125.dmg");
    v125.assets.push(release("v0.2.125", { "Droppen-0.2.124.dmg": "stapled dmg 0.2.124" }).assets[0]);
    setState(s.releases, "v0.2.125");
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /has Droppen-0\.2\.124\.dmg, but its latest\.json announces 0\.2\.125/);
    {
      const t = state();
      const again = t.releases.find((x) => x.tag_name === "v0.2.125");
      again.assets = again.assets.filter((a) => a.name !== "Droppen-0.2.124.dmg");
      again.assets.push(release("v0.2.125", { "Droppen-0.2.125.dmg": "dmg, never notarised" }).assets[0]);
      setState(t.releases, "v0.2.125");
      await refused(["v0.2.126", "--server", join(root, "server-v0.2.126")], /Droppen-0\.2\.125\.dmg has no stapled notarisation ticket/);
    }
  });

  for (const os of ["Linux", "Darwin"]) {
    test(`a carried DMG that is not the one its release lists, or whose list release.yml did not attest (${os})`, async () => {
      env.FAKE_UNAME = os;
      const args = ["v0.2.126", "--server", serverDir("v0.2.126")];
      const name = "Droppen-0.2.125.dmg";
      const mine = dmgImage("stapled dmg 0.2.125");
      const other = dmgImage("stapled dmg, another");
      const s = state();
      const r = s.releases.find((x) => x.tag_name === "v0.2.125");
      const bundle = bundleOf("v0.2.125");
      const listing = (...lines) => sums.replace(/^.*Droppen-0\.2\.125\.dmg\n/m, lines.map((dmg) => `${sha256(dmg)}  ./${name}\n`).join(""));
      const fresh = () => {
        put(r, name, mine);
        setState(s.releases, "v0.2.125");
      };
      fresh();
      const sums = readFileSync(join(filesDir, "v0.2.125", SUMS), "utf8");
      const ok = await run([...args, "--dry-run"]);
      assert.equal(ok.code, 0, ok.stderr);
      for (const [change, why] of [
        // Replaced by one with a ticket of its own.
        [() => put(r, name, other), /Droppen-0\.2\.125\.dmg is not the file its SHA256SUMS lists/],
        [() => put(r, SUMS, listing()), /SHA256SUMS does not list Droppen-0\.2\.125\.dmg/],
        [() => put(r, SUMS, listing(mine, other)), /Droppen-0\.2\.125\.dmg is not the file its SHA256SUMS lists/],
        // The list replaced with it.
        [() => (put(r, name, other), put(r, SUMS, listing(other))), /SHA256SUMS is not attested by .*: Error: verifying/],
        // An attestation of another release's run, or of another workflow's.
        [() => put(r, bundle, attestation("v0.2.125", sums, { ref: "refs/tags/v0.2.124" })), /SHA256SUMS is not attested by .*got refs\/tags\/v0\.2\.124/],
        [() => put(r, bundle, attestation("v0.2.125", sums, { workflow: `${REPO}/.github/workflows/ci.yml` })), /SHA256SUMS is not attested by .*another workflow/],
      ]) {
        fresh();
        change();
        writeFileSync(stateFile, JSON.stringify(s));
        await refused(args, why);
      }
      // No attestation at all: only a Mac's stapler can say then.
      fresh();
      r.assets = r.assets.filter((a) => a.name !== bundle);
      writeFileSync(stateFile, JSON.stringify(s));
      if (os === "Linux") await refused(args, /has no droppen-v0\.2\.125\.sigstore\.json, .*only on a Mac/);
      else {
        const carried = await run([...args, "--dry-run"]);
        assert.equal(carried.code, 0, carried.stderr);
        assert.match(carried.stdout, /note: .*its SHA256SUMS is not attested/);
      }
    });
  }

  test("no release has had latest.json yet: --no-manifest is the way", async () => {
    setState([release("v0.2.124", { "Droppen-0.2.124.dmg": "dmg" })], "v0.2.124");
    await refused(["v0.2.125", "--server", serverDir("v0.2.125")], /No published release has had one yet: pass --no-manifest/);
  });

  test("a prerelease or a draft as the manifest source", async () => {
    // The latest release, v0.2.126, has none, so --manifest-from is asked for.
    const s = state();
    s.releases.unshift(
      release("v0.2.127-rc.1", { "latest.json": manifest("0.2.125") }, { prerelease: true }),
      release("v0.2.127-draft", { "latest.json": manifest("0.2.125") }, { draft: true }),
      release("v0.2.126", { "droppen-v0.2.126-macos-universal.tar.gz": "x" }),
    );
    setState(s.releases, "v0.2.126");
    const server = serverDir("v0.2.127");
    await refused(["v0.2.127", "--server", server, "--manifest-from", "v0.2.127-rc.1"], /is a prerelease/);
    await refused(["v0.2.127", "--server", server, "--manifest-from", "v0.2.127-draft"], /is a draft/);
  });

  test("a carried manifest whose archive is on a prerelease", async () => {
    const s = state();
    s.releases[0].prerelease = true; // v0.2.125 has the archive
    s.releases.unshift(release("v0.2.126", { "latest.json": manifest("0.2.125") }));
    setState(s.releases, "v0.2.126");
    await refused(["v0.2.127", "--server", serverDir("v0.2.127")], /archive of v0\.2\.125, which is a draft or a prerelease/);
  });

  test("a carried manifest that is not older than the release", async () => {
    await refused(["v0.2.125", "--server", serverDir("v0.2.125"), "--manifest-from", "v0.2.125"], /already has a release v0\.2\.125/);
    const s = state();
    s.releases.unshift(release("v0.2.126", { "latest.json": manifest("0.2.127") }));
    setState(s.releases, "v0.2.126");
    await refused(["v0.2.127", "--server", serverDir("v0.2.127")], /announces 0\.2\.127, not older than 0\.2\.127/);
  });

  test("a carried manifest that does not verify against its archive", async () => {
    writeFileSync(join(filesDir, "v0.2.125", "Droppen.app.tar.gz"), "tampered archive");
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /was refused: it does not verify/);
  });

  test("a release that exists already, even as a draft", async () => {
    const s = state();
    s.releases.unshift(release("v0.2.126", {}, { draft: true }));
    setState(s.releases, "v0.2.125");
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /already has a release v0\.2\.126 \(a draft\)/);
  });

  test("the desktop app's manifest for another version, or another signature", async () => {
    await refused(
      ["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126", { announced: "0.2.125" })],
      /announces 0\.2\.125, not 0\.2\.126/,
    );
    const desktop = join(root, "desktop-0.2.126");
    writeFileSync(join(desktop, "updater", "Droppen.app.tar.gz.sig"), "SIG-other\n");
    writeFileSync(join(desktop, "updater", "latest.json"), manifest("0.2.126"));
    await refused(["v0.2.126", "--server", join(root, "server-v0.2.126"), "--desktop", desktop], /names another signature/);
  });

  test("a DMG without its notarisation ticket", async () => {
    await refused(
      ["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126", { dmg: "not notarised" })],
      /no stapled notarisation ticket: run desktop\/notarise\.sh/,
    );
  });

  test("a staged tarball that does not match SHA256SUMS, or a stray file", async () => {
    const server = serverDir("v0.2.126");
    writeFileSync(join(server, "droppen-v0.2.126-macos-universal.tar.gz"), "changed");
    await refused(["v0.2.126", "--server", server], /does not match SHA256SUMS/);
    const other = serverDir("v0.2.127");
    writeFileSync(join(other, "notes.txt"), "x");
    await refused(["v0.2.127", "--server", other], /files release-public\.sh does not make: notes\.txt/);
  });

  test("--desktop off a Mac, unless the caller names the DMG a Mac accepted, and it is that one with its ticket", async () => {
    env.FAKE_UNAME = "Linux";
    const args = ["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop"];
    const desktop = desktopDir("0.2.126", { dmg: dmgImage("dmg 0.2.126") });
    await refused([...args, desktop], /--desktop needs a Mac, .* or --notarised-dmg/);
    await refused([...args, desktop, "--notarised-dmg", "yes"], /--notarised-dmg yes is not a sha256/);
    await refused([...args, desktop, "--notarised-dmg", sha256("another DMG")], /is not the DMG whose notarisation was checked on a Mac/);
    await refused(["v0.2.126", "--server", join(root, "server-v0.2.126"), "--notarised-dmg", sha256("x")], /--notarised-dmg is for the DMG of --desktop/);
    // The file the caller names, but nothing a Mac would have accepted.
    const flipped = dmgImage("dmg 0.2.126");
    flipped[0] ^= 1;
    for (const [dmg, why] of [
      ["stapled dmg", /not a disk image/],
      [dmgImage("dmg", { without: "ticket" }), /no stapled notarisation ticket in its signature/],
      [dmgImage("dmg", { without: "certificate" }), /no certificate signature/],
      [dmgImage("dmg", { without: "directory" }), /no code directory/],
      [dmgImage("dmg", { ticketFor: Buffer.alloc(20, 7) }), /its notarisation ticket is for another file/],
      [flipped, /its data is not what was signed/],
    ]) {
      writeFileSync(join(desktop, "Droppen-0.2.126.dmg"), dmg);
      const r = await refused([...args, desktop, "--notarised-dmg", sha256(dmg)], /no stapled notarisation ticket: run desktop\/notarise\.sh/);
      assert.match(r.stderr, why);
    }
  });

  test("on a Mac too, a DMG that is not the one --notarised-dmg names", async () => {
    await refused(
      ["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126"), "--notarised-dmg", sha256("another DMG")],
      /is not the DMG whose notarisation was checked on a Mac/,
    );
  });

  test("off a Mac, a carried DMG without its ticket", async () => {
    env.FAKE_UNAME = "Linux";
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /v0\.2\.125's Droppen-0\.2\.125\.dmg has no stapled notarisation ticket/);
  });

  test("the desktop app's latest.json that does not verify against its archive", async () => {
    const desktop = desktopDir("0.2.126");
    writeFileSync(join(desktop, "updater", "Droppen.app.tar.gz"), "tampered archive 0.2.126");
    await refused(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktop], /updater\/latest\.json was refused/);
  });

  test("an end-to-end test build as the desktop app", async () => {
    const desktop = desktopDir("0.2.126");
    writeFileSync(join(desktop, "E2E-TEST-BUILD.txt"), "An end-to-end test build.");
    await refused(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktop], /is an end-to-end test build: never published/);
  });

  test("a carried latest.json that announces no release version", async () => {
    writeFileSync(join(filesDir, "v0.2.125", "latest.json"), manifest("0.2.125-rc.1"));
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /announces '0\.2\.125-rc\.1', not a release version/);
  });

  test("a latest-release lookup that fails for another reason than not found", async () => {
    env.FAKE_GH_LATEST_FAILS = "gh: Bad Gateway (HTTP 502)";
    await refused(["v0.2.126", "--server", serverDir("v0.2.126")], /cannot ask .* for its latest release: gh: Bad Gateway \(HTTP 502\)/);
  });

  test("contradictory options", async () => {
    const server = serverDir("v0.2.126");
    await refused(["v0.2.126", "--server", server, "--desktop", desktopDir("0.2.126"), "--no-manifest"], /brings its own latest\.json/);
    await refused(["v0.2.126-rc.1", "--server", server, "--desktop", join(root, "desktop-0.2.126")], /is a prerelease/);
    await refused(["0.2.126", "--server", server], /must look like v1\.2\.3/);
  });
});

describe("a key rotation", () => {
  test("--verify-pubkey checks latest.json with that key instead of tauri.conf.json's", async () => {
    const old = join(root, "old.key.pub");
    writeFileSync(old, "the key installed apps trust\n");
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126"), "--verify-pubkey", old, "--dry-run"]);
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /KEY ROTATION: latest\.json is checked with [0-9A-F]{16} \(.*old\.key\.pub\), the key installed apps trust, not tauri\.conf\.json's [0-9A-F]{16}/);
    const checks = readFileSync(env.FAKE_TOOL_LOG, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line))
      .filter((c) => c[0] === "check");
    assert.ok(checks.length > 0 && checks.every((c) => c[c.indexOf("--pubkey") + 1] === old), JSON.stringify(checks));
    const missing = await run(["v0.2.126", "--server", join(root, "server-v0.2.126"), "--verify-pubkey", join(root, "nope.pub")]);
    assert.notEqual(missing.code, 0);
    assert.match(missing.stderr, /--verify-pubkey .*nope\.pub: no such file/);
  });

  test("--verify-pubkey refuses the app's own key, even as a copy", async () => {
    const copy = join(root, "same.json");
    writeFileSync(copy, readFileSync(fileURLToPath(new URL("../desktop/src-tauri/tauri.conf.json", import.meta.url))));
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--verify-pubkey", copy, "--dry-run"]);
    assert.notEqual(r.code, 0, r.stdout);
    assert.match(r.stderr, /--verify-pubkey is tauri\.conf\.json's own key \([0-9A-F]{16}\): without a rotation, leave it out/);
    assert.deepEqual(writes(), []);
  });
});

describe("after publishing", () => {
  test("a latest release that does not serve the latest.json uploaded is said loudly", async () => {
    env.FAKE_CURL_STALE = "1";
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126")]);
    assert.notEqual(r.code, 0, r.stdout);
    assert.match(r.stderr, /v0\.2\.126 is published, but .* does not serve the latest\.json uploaded: look now/);
    assert.equal(state().latest, "v0.2.126", "published by then");
  });
});

describe("a draft that is not right is never published", () => {
  test("an upload that lost a file leaves the draft unpublished and the latest release as it was", async () => {
    env.FAKE_GH_DROP = "Droppen.app.tar.gz.sig";
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126")]);
    assert.notEqual(r.code, 0);
    assert.match(r.stderr, /does not hold exactly the files above/);
    assert.ok(!writes().some((c) => c[1] === "edit"), "never published");
    const s = state();
    assert.equal(s.latest, "v0.2.125");
    assert.equal(s.releases.find((x) => x.tag_name === "v0.2.126").draft, true);
  });
});

describe("what release.yml attests", () => {
  test("--sums-out writes the SHA256SUMS that is published, and --sums-expected holds the release to it", async () => {
    const server = serverDir("v0.2.126");
    const desktop = desktopDir("0.2.126");
    const sums = join(root, "SHA256SUMS.attested");
    const dry = await run(["v0.2.126", "--server", server, "--desktop", desktop, "--dry-run", "--sums-out", sums]);
    assert.equal(dry.code, 0, dry.stderr);
    assert.deepEqual(writes(), []);
    const r = await run(["v0.2.126", "--server", server, "--desktop", desktop, "--sums-expected", sums]);
    assert.equal(r.code, 0, r.stderr);
    assert.equal(readFileSync(join(filesDir, "v0.2.126", "SHA256SUMS"), "utf8"), readFileSync(sums, "utf8"));
    assert.match(readFileSync(sums, "utf8"), / {2}\.\/latest\.json\n$/);
  });

  test("a release whose SHA256SUMS is not the one expected writes nothing", async () => {
    const sums = join(root, "SHA256SUMS.attested");
    writeFileSync(sums, "something else\n");
    const r = await run(["v0.2.126", "--server", serverDir("v0.2.126"), "--desktop", desktopDir("0.2.126"), "--sums-expected", sums]);
    assert.notEqual(r.code, 0, r.stdout);
    assert.match(r.stderr, /is not .*SHA256SUMS\.attested byte for byte .*nothing was written/);
    assert.deepEqual(writes(), []);
  });

  test("--local-only checks the files and asks the repository nothing", async () => {
    // v0.2.125 is published already: a dry run of it can only check its files.
    const sums = join(root, "SHA256SUMS.local");
    const r = await run(["v0.2.125", "--server", serverDir("v0.2.125"), "--desktop", desktopDir("0.2.125"), "--dry-run", "--local-only", "--sums-out", sums]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(calls(), []);
    assert.match(r.stdout, /was not asked anything, and nothing was written/);
    const listed = readFileSync(sums, "utf8").trim().split("\n").map((line) => line.split("  ./")[1]);
    assert.deepEqual(listed, [
      "droppen-v0.2.125-macos-universal.tar.gz",
      "Droppen-0.2.125.dmg",
      "Droppen.app.tar.gz",
      "Droppen.app.tar.gz.sig",
      "latest.json",
    ]);
    const bad = await run(["v0.2.125", "--server", join(root, "server-v0.2.125"), "--local-only"]);
    assert.notEqual(bad.code, 0);
    assert.match(bad.stderr, /--local-only is for a --dry-run/);
  });
});

describe("release.yml's jobs: the manifest tool only where nothing else is at stake", () => {
  const toolCalls = () => (existsSync(env.FAKE_TOOL_LOG) ? readFileSync(env.FAKE_TOOL_LOG, "utf8").trim().split("\n").filter(Boolean) : []);

  test("--sums-only writes the SHA256SUMS a checked dry run writes, runs no manifest tool and writes nothing", async () => {
    // Server-only: the carried latest.json and DMG are in it too.
    const server = serverDir("v0.2.126");
    const checked = join(root, "SHA256SUMS.checked");
    const dry = await run(["v0.2.126", "--server", server, "--dry-run", "--sums-out", checked]);
    assert.equal(dry.code, 0, dry.stderr);
    rmSync(env.FAKE_TOOL_LOG, { force: true });
    const only = join(root, "SHA256SUMS.only");
    const r = await run(["v0.2.126", "--server", server, "--sums-only", only]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(toolCalls(), []);
    assert.deepEqual(writes(), []);
    assert.equal(readFileSync(only, "utf8"), readFileSync(checked, "utf8"));
    assert.match(readFileSync(only, "utf8"), /\.\/Droppen-0\.2\.125\.dmg\n.*\.\/latest\.json\n$/s);
  });

  test("--skip-manifest-check publishes without the tool, held to --sums-expected", async () => {
    const server = serverDir("v0.2.126");
    const desktop = desktopDir("0.2.126");
    const sums = join(root, "SHA256SUMS.attested");
    assert.equal((await run(["v0.2.126", "--server", server, "--desktop", desktop, "--sums-only", sums])).code, 0);
    rmSync(env.FAKE_TOOL_LOG, { force: true });
    const r = await run(["v0.2.126", "--server", server, "--desktop", desktop, "--skip-manifest-check", "--sums-expected", sums]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(toolCalls(), []);
    assert.equal(state().latest, "v0.2.126");
    const rotation = await run(["v0.2.127", "--server", server, "--skip-manifest-check", "--verify-pubkey", sums]);
    assert.notEqual(rotation.code, 0);
    assert.match(rotation.stderr, /--verify-pubkey is a manifest check/);
  });
});

describe("publishing in the source repository", () => {
  test("the installer, the INSTALL texts and the attestation bundles go up in the draft; --verify-tag makes it for the existing tag", async () => {
    const server = serverDir("v0.2.126");
    for (const name of ["install.sh", "INSTALL-macos.txt", "INSTALL-linux.txt", "web-manifest.sigstore.json", "droppen-v0.2.126.sigstore.json"]) {
      writeFileSync(join(server, name), `${name}\n`);
    }
    const r = await run(["v0.2.126", "--server", server, "--desktop", desktopDir("0.2.126"), "--verify-tag"]);
    assert.equal(r.code, 0, r.stderr);
    const create = writes()[0];
    assert.ok(create.includes("--verify-tag") && create.includes("--draft"), JSON.stringify(create));
    const names = state().releases.find((x) => x.tag_name === "v0.2.126").assets.map((a) => a.name);
    for (const name of ["install.sh", "INSTALL-macos.txt", "INSTALL-linux.txt", "web-manifest.sigstore.json", "droppen-v0.2.126.sigstore.json"]) {
      assert.ok(names.includes(name), name);
    }
    assert.equal(names.at(-1), "latest.json");
    // Anything else is still refused.
    writeFileSync(join(server, "INSTALL-windows.txt"), "no\n");
    const stray = await run(["v0.2.126", "--server", server, "--dry-run"]);
    assert.notEqual(stray.code, 0);
    assert.match(stray.stderr, /holds files release-public\.sh does not make: INSTALL-windows\.txt/);
  });
});

describe("the installer's signed checksums", () => {
  const keyPair = () => generateKeyPairSync("ec", { namedCurve: "prime256v1" });
  const pinning = (publicKey) => `#!/bin/sh\nSUMS_KEY='${publicKey.export({ type: "spki", format: "pem" }).trimEnd()}'\n`;

  test("once install.sh pins a release key, SHA256SUMS-server and its signature go up with the release", async () => {
    const { publicKey, privateKey } = keyPair();
    const server = serverDir("v0.2.126");
    writeFileSync(join(server, "install.sh"), pinning(publicKey));
    writeFileSync(join(server, "SHA256SUMS-server.sig"), sign("sha256", readFileSync(join(server, "SHA256SUMS")), privateKey));
    const r = await run(["v0.2.126", "--server", server, "--desktop", desktopDir("0.2.126")]);
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stdout, /SHA256SUMS-server\.sig checks out with the release key install\.sh pins/);
    const names = state().releases.find((x) => x.tag_name === "v0.2.126").assets.map((a) => a.name);
    assert.ok(names.includes("SHA256SUMS-server") && names.includes("SHA256SUMS-server.sig"), names.join(" "));
    assert.equal(readFileSync(join(filesDir, "v0.2.126", "SHA256SUMS-server"), "utf8"), readFileSync(join(server, "SHA256SUMS"), "utf8"));
    assert.doesNotMatch(readFileSync(join(filesDir, "v0.2.126", "SHA256SUMS"), "utf8"), /SHA256SUMS-server/);
  });

  test("a pinned key and no signature, or a signature that does not check out, stop before anything is written", async () => {
    const { publicKey, privateKey } = keyPair();
    const server = serverDir("v0.2.126");
    writeFileSync(join(server, "install.sh"), pinning(publicKey));
    const missing = await run(["v0.2.126", "--server", server, "--desktop", desktopDir("0.2.126")]);
    assert.notEqual(missing.code, 0);
    assert.match(missing.stderr, /has no SHA256SUMS-server\.sig/);

    writeFileSync(join(server, "SHA256SUMS-server.sig"), sign("sha256", Buffer.from("something else\n"), privateKey));
    const wrong = await run(["v0.2.126", "--server", server, "--dry-run", "--local-only"]);
    assert.notEqual(wrong.code, 0);
    assert.match(wrong.stderr, /is not a signature over .*SHA256SUMS by the release key install\.sh pins/);

    writeFileSync(join(server, "SHA256SUMS-server.sig"), sign("sha256", readFileSync(join(server, "SHA256SUMS")), keyPair().privateKey));
    const other = await run(["v0.2.126", "--server", server, "--dry-run", "--local-only"]);
    assert.notEqual(other.code, 0);
    assert.match(other.stderr, /by the release key install\.sh pins/);
    assert.deepEqual(writes(), []);
  });

  test("a signature with no key pinned to check it is refused", async () => {
    const server = serverDir("v0.2.126");
    writeFileSync(join(server, "install.sh"), "#!/bin/sh\nSUMS_KEY=''\n");
    writeFileSync(join(server, "SHA256SUMS-server.sig"), "sig");
    const r = await run(["v0.2.126", "--server", server, "--dry-run", "--local-only"]);
    assert.notEqual(r.code, 0);
    assert.match(r.stderr, /no install\.sh beside it that pins a release key/);
  });
});

describe("under the runner's locale", () => {
  // macOS runners sort in en_US.UTF-8, which mixes upper and lower case: the
  // draft's files (listed as node sorts, by code unit) must still compare
  // equal to the expected ones.
  test("a draft with mixed-case file names is published", async () => {
    env.LC_ALL = "en_US.UTF-8";
    env.LANG = "en_US.UTF-8";
    const server = serverDir("v0.2.126");
    for (const name of ["install.sh", "INSTALL-macos.txt", "INSTALL-linux.txt", "web-manifest.sigstore.json", "droppen-v0.2.126.sigstore.json"]) {
      writeFileSync(join(server, name), `${name}\n`);
    }
    const r = await run(["v0.2.126", "--server", server, "--desktop", desktopDir("0.2.126")]);
    assert.equal(r.code, 0, r.stderr);
    assert.equal(state().latest, "v0.2.126");
    assert.equal(state().releases.find((x) => x.tag_name === "v0.2.126").draft, false);
  });
});

describe("the Linux app", () => {
  /** Runs, and checks that it failed with `message` and wrote nothing. */
  async function refused(args, message) {
    const r = await run(args);
    assert.notEqual(r.code, 0, r.stdout);
    assert.match(r.stderr, message);
    assert.deepEqual(writes(), []);
    return r;
  }
  const names = (call) => call.filter((a) => a.startsWith("/")).map((a) => a.split("/").pop());
  const toolChecks = () =>
    existsSync(env.FAKE_TOOL_LOG)
      ? readFileSync(env.FAKE_TOOL_LOG, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line))
          .filter((c) => c[0] === "check")
      : [];
  const listed = (sums) =>
    readFileSync(sums, "utf8")
      .trim()
      .split("\n")
      .map((line) => line.split("  ./")[1]);

  test("with both apps: the Linux files and their signatures go up after the Mac's, before latest.json, in SHA256SUMS", async () => {
    const server = serverDir("v0.2.126");
    const [desktop, linux] = bothApps("0.2.126");
    const both = ["v0.2.126", "--server", server, "--desktop", desktop, "--desktop-linux", linux];
    const sums = join(root, "SHA256SUMS.attested");
    const dry = await run([...both, "--dry-run", "--sums-out", sums]);
    assert.equal(dry.code, 0, dry.stderr);
    assert.deepEqual(writes(), []);
    // The dry run says which files would go up, the Linux app's in a write of their own.
    const planned = dry.stdout.split("\n").filter((line) => line.startsWith("would run:"));
    assert.equal(planned.length, 5, dry.stdout);
    assert.match(planned[1], /^would run: gh release upload v0\.2\.126 .*\/Droppen-0\.2\.126\.dmg /);
    assert.match(planned[2], /^would run: gh release upload v0\.2\.126 .*\/Droppen-0\.2\.126-aarch64\.AppImage .*\/Droppen-0\.2\.126-linux-sources\.tar$/);
    assert.match(planned[3], /^would run: gh release upload v0\.2\.126 .*\/latest\.json$/);
    assert.match(dry.stdout, /ok: Droppen-0\.2\.126-aarch64\.AppImage Droppen-0\.2\.126-aarch64\.AppImage\.sig .* Droppen-0\.2\.126-linux-sources\.tar/);
    const all = [
      "droppen-v0.2.126-macos-universal.tar.gz",
      "Droppen-0.2.126.dmg",
      "Droppen.app.tar.gz",
      "Droppen.app.tar.gz.sig",
      ...linuxUpload("0.2.126"),
      "latest.json",
    ];
    assert.deepEqual(listed(sums), all);
    // --local-only sums the same files: none is carried.
    const local = join(root, "SHA256SUMS.local");
    assert.equal((await run([...both, "--dry-run", "--local-only", "--sums-out", local])).code, 0);
    assert.equal(readFileSync(local, "utf8"), readFileSync(sums, "utf8"));

    const r = await run([...both, "--sums-expected", sums]);
    assert.equal(r.code, 0, r.stderr);
    const w = writes();
    assert.deepEqual(
      w.map((c) => c[1]),
      ["create", "upload", "upload", "upload", "edit"],
    );
    assert.deepEqual(names(w[1]), ["Droppen-0.2.126.dmg", "Droppen.app.tar.gz", "Droppen.app.tar.gz.sig"]);
    assert.deepEqual(names(w[2]), linuxUpload("0.2.126"));
    assert.deepEqual(names(w[3]), ["latest.json"]);
    const published = state().releases.find((x) => x.tag_name === "v0.2.126");
    assert.equal(published.assets.at(-1).name, "latest.json");
    assert.equal(state().latest, "v0.2.126");
    // Every check of latest.json verified both AppImages against their own signatures.
    const checks = toolChecks();
    assert.ok(checks.length > 0);
    for (const arch of ARCHES) {
      const appimage = join(linux, `Droppen-0.2.126-${arch}.AppImage`);
      assert.ok(
        checks.every((c) => c[c.indexOf(`${arch}=${appimage},${appimage}.sig`) - 1] === "--linux"),
        JSON.stringify(checks),
      );
    }
  });

  test("without the desktop apps: the AppImages, .debs, LIBRARIES and sources tar are carried forward, byte for byte, never their signatures", async () => {
    withLinuxRelease();
    const r = await run(["v0.2.127", "--server", serverDir("v0.2.127")]);
    assert.equal(r.code, 0, r.stderr);
    assert.deepEqual(
      calls()
        .filter((c) => c[1] === "download")
        .map((c) => [c[2], c[c.indexOf("--pattern") + 1]]),
      [
        ["v0.2.126", "latest.json"],
        ["v0.2.126", "Droppen.app.tar.gz"],
        ["v0.2.126", "Droppen-0.2.126.dmg"],
        ["v0.2.126", "SHA256SUMS"],
        ["v0.2.126", "droppen-v0.2.126.sigstore.json"],
        ...linuxNames("0.2.126").map((name) => ["v0.2.126", name]),
      ],
    );
    const w = writes();
    assert.deepEqual(
      w.map((c) => c[1]),
      ["create", "upload", "upload", "upload", "edit"],
    );
    assert.deepEqual(names(w[1]), ["Droppen-0.2.126.dmg"]);
    assert.deepEqual(names(w[2]), linuxNames("0.2.126"));
    assert.deepEqual(names(w[3]), ["latest.json"]);
    for (const name of [...linuxNames("0.2.126"), "latest.json"]) {
      assert.deepEqual(readFileSync(join(filesDir, "v0.2.127", name)), readFileSync(join(filesDir, "v0.2.126", name)), name);
    }
    const published = state()
      .releases.find((x) => x.tag_name === "v0.2.127")
      .assets.map((a) => a.name);
    assert.ok(!published.some((name) => name.endsWith(".sig")), published.join(" "));
    const sums = readFileSync(join(filesDir, "v0.2.127", "SHA256SUMS"), "utf8");
    for (const name of linuxNames("0.2.126")) assert.ok(sums.includes(`  ./${name}\n`), name);
    // The carried AppImages were checked against the signatures latest.json
    // offers them with (the stand-in refuses any other .sig).
    const linuxCheck = toolChecks().find((c) => c.includes("--linux"));
    assert.ok(linuxCheck, JSON.stringify(toolChecks()));
    assert.deepEqual(
      linuxCheck.flatMap((arg, i) => (arg === "--linux" ? [linuxCheck[i + 1].replace(/=.*\/(.*),.*\/(.*)$/, "=$1,$2")] : [])),
      ARCHES.map((arch) => `${arch}=Droppen-0.2.126-${arch}.AppImage,Droppen-0.2.126-${arch}.AppImage.sig`),
    );
    assert.match(r.stdout, /ok: v0\.2\.126's Droppen-0\.2\.126-aarch64\.AppImage .* Droppen-0\.2\.126-linux-sources\.tar go on v0\.2\.127 unchanged/);

    // What release.yml attests lists them as the checked dry run does.
    const server = serverDir("v0.2.128");
    rmSync(env.FAKE_TOOL_LOG, { force: true });
    const checked = join(root, "SHA256SUMS.checked");
    assert.equal((await run(["v0.2.128", "--server", server, "--dry-run", "--sums-out", checked])).code, 0);
    const only = join(root, "SHA256SUMS.only");
    rmSync(env.FAKE_TOOL_LOG, { force: true });
    assert.equal((await run(["v0.2.128", "--server", server, "--sums-only", only])).code, 0);
    assert.deepEqual(toolChecks(), []);
    assert.equal(readFileSync(only, "utf8"), readFileSync(checked, "utf8"));
    assert.deepEqual(listed(only).slice(1), ["Droppen-0.2.126.dmg", ...linuxNames("0.2.126"), "latest.json"]);
  });

  test("an AppImage is never carried forward without the sources tar of its version", async () => {
    withLinuxRelease({ omit: ["Droppen-0.2.126-linux-sources.tar"] });
    const server = serverDir("v0.2.127");
    await refused(
      ["v0.2.127", "--server", server],
      /v0\.2\.126 has Droppen-0\.2\.126-aarch64\.AppImage but not Droppen-0\.2\.126-linux-sources\.tar, the corresponding source of the libraries it bundles/,
    );
    // Another version's sources are not its sources.
    withLinuxRelease({ omit: ["Droppen-0.2.126-linux-sources.tar"] });
    const s = state();
    s.releases[0].assets.push(release("v0.2.126", { "Droppen-0.2.125-linux-sources.tar": sourcesTar() }).assets[0]);
    setState(s.releases, "v0.2.126");
    await refused(["v0.2.127", "--server", server], /has Droppen-0\.2\.126-aarch64\.AppImage but not Droppen-0\.2\.126-linux-sources\.tar/);
    // Nor is a file that is no tar archive.
    withLinuxRelease();
    writeFileSync(join(filesDir, "v0.2.126", "Droppen-0.2.126-linux-sources.tar"), "not a tar");
    await refused(["v0.2.127", "--server", server], /v0\.2\.126's Droppen-0\.2\.126-linux-sources\.tar is not a tar archive/);
  });

  test("what is carried is the whole Linux app of the version latest.json announces, the AppImages it signed", async () => {
    const server = serverDir("v0.2.127");
    withLinuxRelease({ omit: ["droppen_0.2.126_arm64.deb"] });
    await refused(["v0.2.127", "--server", server], /not the Linux app's files of 0\.2\.126, the version its latest\.json announces/);
    withLinuxRelease();
    writeFileSync(join(filesDir, "v0.2.126", "Droppen-0.2.126-x86_64.AppImage"), "tampered AppImage");
    await refused(["v0.2.127", "--server", server], /v0\.2\.126's AppImages were refused: they are not the ones v0\.2\.126's latest\.json offers/);
    // A latest.json that offers the AppImages, on a release without them.
    withLinuxRelease({ omit: linuxUpload("0.2.126") });
    await refused(["v0.2.127", "--server", server], /offers the AppImages of 0\.2\.126, but v0\.2\.126 has none of the Linux app's files/);
    // The Linux app's files, with a latest.json that does not offer them.
    withLinuxRelease();
    writeFileSync(join(filesDir, "v0.2.126", "latest.json"), manifest("0.2.126"));
    await refused(["v0.2.127", "--server", server], /v0\.2\.126 has the Linux app's files .*, but its latest\.json does not offer the AppImages/);
  });

  test("--desktop-linux takes the whole Linux app, each AppImage signed as latest.json offers it, with its sources", async () => {
    const server = serverDir("v0.2.126");
    const [desktop, linux] = bothApps("0.2.126");
    const both = ["v0.2.126", "--server", server, "--desktop", desktop, "--desktop-linux", linux];
    const sources = join(linux, "Droppen-0.2.126-linux-sources.tar");
    const sig = join(linux, "Droppen-0.2.126-x86_64.AppImage.sig");
    const appimage = join(linux, "Droppen-0.2.126-aarch64.AppImage");
    const latest = join(desktop, "updater", "latest.json");

    rmSync(sources);
    await refused(both, /no .*\/Droppen-0\.2\.126-linux-sources\.tar: the Linux app is published with all its files/);
    writeFileSync(sources, "not a tar");
    await refused(both, /Droppen-0\.2\.126-linux-sources\.tar is not a tar archive of the AppImages' library sources/);
    writeFileSync(sources, sourcesTar());

    rmSync(sig);
    await refused(both, /no .*\/Droppen-0\.2\.126-x86_64\.AppImage\.sig \(droppen-update-signer sign/);
    writeFileSync(sig, "SIG-other\n");
    await refused(both, /does not offer Droppen-0\.2\.126-x86_64\.AppImage with Droppen-0\.2\.126-x86_64\.AppImage\.sig/);
    writeFileSync(sig, "SIG-0.2.126-x86_64\n");

    writeFileSync(latest, manifest("0.2.126"));
    await refused(both, /does not offer Droppen-0\.2\.126-aarch64\.AppImage with/);
    writeFileSync(latest, linuxManifest("0.2.126"));

    writeFileSync(appimage, "tampered AppImage");
    await refused(both, /updater\/latest\.json was refused/);
    writeFileSync(appimage, "an AppImage");

    writeFileSync(join(linux, "E2E-TEST-BUILD.txt"), "An end-to-end test build.");
    await refused(both, /linux-0\.2\.126 is an end-to-end test build: never published/);
    rmSync(join(linux, "E2E-TEST-BUILD.txt"));

    const r = await run(both);
    assert.equal(r.code, 0, r.stderr);
  });

  test("a sources tar that is not a plain tar is refused before tar reads it: no decompressor on PATH ever runs", async () => {
    const server = serverDir("v0.2.126");
    const [desktop, linux] = bothApps("0.2.126");
    const both = ["v0.2.126", "--server", server, "--desktop", desktop, "--desktop-linux", linux];
    const sources = join(linux, "Droppen-0.2.126-linux-sources.tar");
    // The programs tar would hand a compressed archive to, first on PATH:
    // each says it ran.
    const ran = join(root, "decompressors.log");
    for (const name of ["zstd", "unzstd", "lz4", "lzop", "lrzip", "grzip", "xz", "bzip2", "gzip"]) {
      writeFileSync(join(fakes, name), `#!/bin/sh\necho "${name} $*" >>'${ran}'\nexit 1\n`);
      chmodSync(join(fakes, name), 0o755);
    }
    const plain = sourcesTar();
    const notATar = /Droppen-0\.2\.126-linux-sources\.tar is not a tar archive of the AppImages' library sources/;

    writeFileSync(sources, Buffer.concat([Buffer.from([0x28, 0xb5, 0x2f, 0xfd]), plain]));
    const zstd = await refused(both, notATar);
    assert.match(zstd.stderr, /is compressed \(its first bytes are 28b52ffd\)/);
    writeFileSync(sources, gzipSync(plain));
    await refused(both, notATar);
    writeFileSync(sources, Buffer.alloc(1024));
    const blank = await refused(both, notATar);
    assert.match(blank.stderr, /no ustar header/);
    assert.equal(existsSync(ran), false, existsSync(ran) ? readFileSync(ran, "utf8") : "");

    writeFileSync(sources, plain);
    const r = await run(both);
    assert.equal(r.code, 0, r.stderr);
  });

  test("notes that name this version's AppImage need --desktop-linux", async () => {
    const dir = serverDir("v0.2.126");
    writeFileSync(join(dir, "NOTES.md"), "## Droppen App\n\n`Droppen-0.2.126.dmg` for the Mac, `Droppen-0.2.126-x86_64.AppImage` for Linux.\n");
    await refused(["v0.2.126", "--server", dir, "--desktop", desktopDir("0.2.126")], /NOTES\.md announces Droppen-0\.2\.126-x86_64\.AppImage, but there is no --desktop-linux/);
    const [desktop, linux] = bothApps("0.2.126");
    const r = await run(["v0.2.126", "--server", dir, "--desktop", desktop, "--desktop-linux", linux]);
    assert.equal(r.code, 0, r.stderr);
    // A server-only release after it, whose notes name only that earlier app, carries it forward.
    const next = serverDir("v0.2.127");
    writeFileSync(join(next, "NOTES.md"), "A server fix. The Linux app stays `Droppen-0.2.126-x86_64.AppImage`.\n");
    const carried = await run(["v0.2.127", "--server", next]);
    assert.equal(carried.code, 0, carried.stderr);
    for (const name of linuxNames("0.2.126")) {
      assert.deepEqual(readFileSync(join(filesDir, "v0.2.127", name)), readFileSync(join(linux, name)), name);
    }
  });

  test("once a published latest.json offers the AppImages, a release of the desktop app needs the Linux app too", async () => {
    withLinuxRelease();
    await refused(
      ["v0.2.127", "--server", serverDir("v0.2.127"), "--desktop", desktopDir("0.2.127")],
      /v0\.2\.126's latest\.json offers the Linux app's AppImages: a release with the desktop app needs --desktop-linux too/,
    );
    // Still so once a server-only release has carried it forward.
    const carried = await run(["v0.2.127", "--server", join(root, "server-v0.2.127")]);
    assert.equal(carried.code, 0, carried.stderr);
    rmSync(logFile);
    await refused(["v0.2.128", "--server", serverDir("v0.2.128"), "--desktop", desktopDir("0.2.128")], /v0\.2\.127's latest\.json offers the Linux app's AppImages/);
    const [desktop, linux] = bothApps("0.2.128");
    const r = await run(["v0.2.128", "--server", join(root, "server-v0.2.128"), "--desktop", desktop, "--desktop-linux", linux]);
    assert.equal(r.code, 0, r.stderr);
    assert.equal(state().latest, "v0.2.128");
  });

  test("contradictory options", async () => {
    const server = serverDir("v0.2.126");
    const [desktop, linux] = bothApps("0.2.126");
    await refused(["v0.2.126", "--server", server, "--desktop-linux", linux], /--desktop-linux needs --desktop: the Linux and macOS apps ship together/);
    await refused(["v0.2.126-rc.1", "--server", server, "--desktop", desktop, "--desktop-linux", linux], /is a prerelease/);
    await refused(
      ["v0.2.126", "--server", server, "--desktop", desktop],
      /latest\.json offers the Linux app's AppImages \(linux-aarch64-appimage linux-x86_64-appimage\), but there is no --desktop-linux/,
    );
  });
});
