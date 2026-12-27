#!/usr/bin/env node
// Runs droppen-update-signer built as WebAssembly, in the place of the native
// program and with its command line (DROPPEN_UPDATE_SIGNER,
// desktop/updater-artifacts.sh):
//
//   DROPPEN_UPDATE_SIGNER_WASM=<file> DROPPEN_UPDATE_SIGNER_SHA256=<sha256> \
//     desktop/update-signer/sign.mjs sign <file> --version <version>
//
// .github/workflows/release.yml builds the signer on Linux and signs on a Mac:
// one WebAssembly file runs on both, so the release needs no Mac to build it.
// The Node is the machine's own, and nothing is downloaded.
//
// The program gets what it needs and no more: the two variables that hold the
// key and its password (never on a command line), and the directory of the
// file it signs, where it writes <file>.sig. It runs only if its bytes have
// the sha256 given. A <file>.sig that is there already is refused, and none
// is left behind by a run that fails: a signature found afterwards is this
// run's.

import { createHash } from "node:crypto";
import { lstatSync, readFileSync, realpathSync, rmSync, statSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { WASI } from "node:wasi";

// The oldest Node this was tested with (sign.test.sh), and the one GitHub's
// macOS 26 runners have. Node 22's WASI crashes on this program.
const OLDEST_NODE = [24, 24, 0];
const SECRETS = ["TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"];

function fail(why) {
  console.error(`sign.mjs: ${why}`);
  process.exit(1);
}

// Three plain numbers: a prerelease of a version is not that version.
if (!/^\d+\.\d+\.\d+$/.test(process.versions.node)) fail(`Node ${process.versions.node} is not a released version`);
const node = process.versions.node.split(".").map(Number);
const older = OLDEST_NODE.map((n, i) => node[i] - n).find((difference) => difference !== 0) < 0;
if (older) fail(`Node ${process.versions.node} is older than ${OLDEST_NODE.join(".")}, the oldest this was tested with`);
console.error(`sign.mjs: Node ${process.versions.node} (${process.execPath})`);

const [command, file, option, version, ...rest] = process.argv.slice(2);
if (command !== "sign" || !file || file.startsWith("-") || option !== "--version" || !version || rest.length > 0) {
  fail("usage: sign.mjs sign <file> --version <version>, with the key in TAURI_SIGNING_PRIVATE_KEY");
}
const { DROPPEN_UPDATE_SIGNER_WASM: wasm, DROPPEN_UPDATE_SIGNER_SHA256: expected } = process.env;
if (!wasm || !/^[0-9a-f]{64}$/.test(expected ?? "")) fail("DROPPEN_UPDATE_SIGNER_WASM and DROPPEN_UPDATE_SIGNER_SHA256 must name the program and its sha256");

let program;
let directory;
try {
  program = readFileSync(wasm);
  directory = realpathSync(dirname(file));
  if (!statSync(join(directory, basename(file))).isFile()) fail(`${file} is not a file`);
} catch (error) {
  fail(error.message);
}
// Checked on the bytes that run, not on the file they came from.
const sha256 = createHash("sha256").update(program).digest("hex");
if (sha256 !== expected) fail(`${wasm} is ${sha256}, not ${expected}: not the signer that was built`);

const signature = `${join(directory, basename(file))}.sig`;
// lstat: a link that leads nowhere is there too.
if (lstatSync(signature, { throwIfNoEntry: false })) fail(`${file}.sig is there already`);

const wasi = new WASI({
  version: "preview1",
  args: ["droppen-update-signer", "sign", join(directory, basename(file)), "--version", version],
  env: Object.fromEntries(SECRETS.filter((name) => name in process.env).map((name) => [name, process.env[name]])),
  preopens: { [directory]: directory },
});
let status = 1;
let problem;
try {
  const module = await WebAssembly.compile(program);
  status = wasi.start(await WebAssembly.instantiate(module, wasi.getImportObject())) ?? 0;
} catch (error) {
  // A trap in the program (a panic prints its own message first).
  problem = `the signer stopped: ${error.name}`;
}
if (status === 0 && !(statSync(signature, { throwIfNoEntry: false })?.size > 0)) problem = `the signer says it signed, but ${file}.sig is empty or not there`;
if (status !== 0 || problem) rmSync(signature, { force: true });
if (problem) fail(problem);
process.exitCode = status;
