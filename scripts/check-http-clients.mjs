#!/usr/bin/env node
/**
 * Every reqwest client the repository builds takes no proxy from the
 * environment (`.no_proxy()` in its builder chain), unless {@link OUTBOUND}
 * lists it. reqwest reads `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` (either
 * case) unless told not to, and most clients here talk to this computer's
 * own server, an agent's bridge or a hub the agent's websocket reaches
 * directly: a proxy would be handed the bearer token those requests carry,
 * and could not reach a loopback address anyway. A client that goes out to
 * an address the user chose (a webhook, a chat provider, an update server)
 * keeps the user's proxy, and is listed with why.
 *
 * From the Rust sources under {@link ROOTS}, comments left out, every
 * `reqwest::Client::builder()`, `Client::new()`, `Client::default()` and
 * `ClientBuilder::new()` (also unqualified, in a file that imports reqwest's
 * `Client` or `ClientBuilder`). A builder takes no proxy when `.no_proxy()`
 * is in the same chain, up to its `.build()` or the end of the expression;
 * `new()` and `default()` always take one. A client made through `Default`
 * (`unwrap_or_default()`, a derived field) is not seen.
 *
 * {@link OUTBOUND} gives each listed file its exact number of clients that
 * take a proxy: one more is a problem (list it, with why, or give it
 * `.no_proxy()`), and so is one fewer (lower the number).
 *
 *   node scripts/check-http-clients.mjs        (pnpm check:http-clients)
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { codeOnly } from "./check-open-boundary.mjs";

/** Where the Rust sources are: the server's workspace and the desktop app's. */
export const ROOTS = ["crates", "desktop"];

/**
 * Clients that take the user's proxy, because they go out to an address the
 * user (or the hub's operator) chose rather than to this computer: each file,
 * how many such clients it builds, and why. Keep it short.
 */
export const OUTBOUND = [
  // `no_redirect_client`: the webhooks (Bark, Web Push) to the endpoints the
  // user configured.
  { file: "crates/droppen-base/src/outbound.rs", clients: 1, why: "webhooks to the endpoints the user configured" },
  // The OpenAI-compatible API the user configured for chats.
  { file: "crates/droppen-drive/src/chats/mod.rs", clients: 1, why: "the chat provider the user configured" },
  // A plugin's `fetch`, to the address it names.
  { file: "crates/droppen-plugins/src/routes.rs", clients: 1, why: "a plugin's fetch to the address it names" },
  // An opt-in, by-hand run against a real hub, never run by CI.
  { file: "crates/droppen-devkit/examples/rottest.rs", clients: 1, why: "a by-hand run against a real hub" },
  // The update manifest, archive and release notes; its two tests build the
  // same configuration against a loopback stand-in.
  { file: "desktop/src-tauri/src/updater.rs", clients: 3, why: "the update server, and the tests of that client" },
];

/** A reqwest client being made: `reqwest::Client::builder()` and the like. */
const QUALIFIED = /\breqwest::(?:blocking::)?(Client::(?:builder|new|default)|ClientBuilder::(?:new|default))\s*\(\s*\)/g;
/** The same unqualified, for a file that imports them. */
const UNQUALIFIED = /(?<![\w:])(Client::(?:builder|new|default)|ClientBuilder::(?:new|default))\s*\(\s*\)/g;
/** `use reqwest::Client;`, `use reqwest::{Client, Method};` and the like. */
const IMPORT = /\buse\s+reqwest::(?:blocking::)?(?:\{([^}]*)\}|(Client(?:Builder)?)\b)/g;

/** Whether `code` imports reqwest's `Client` or `ClientBuilder` under its own name. */
function importsClient(code) {
  for (const m of code.matchAll(IMPORT)) {
    if (m[2]) return true;
    if (m[1].split(",").some((item) => /^\s*Client(?:Builder)?\s*$/.test(item))) return true;
  }
  return false;
}

/**
 * The rest of the builder chain that starts at `from`: up to and with its
 * `.build()`, or to where the expression it is in ends (a `;`, a `,` or a
 * bracket closed at its own depth). Strings are skipped whole.
 */
export function chainAt(code, from) {
  let depth = 0;
  let i = from;
  while (i < code.length) {
    const c = code[i];
    if (c === '"') {
      i++;
      while (i < code.length && code[i] !== '"') i += code[i] === "\\" ? 2 : 1;
    } else if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") {
      if (depth === 0) break;
      depth--;
    } else if (depth === 0 && (c === ";" || c === ",")) break;
    else if (depth === 0 && code.startsWith(".build()", i)) return code.slice(from, i + ".build()".length);
    i++;
  }
  return code.slice(from, i);
}

/**
 * The reqwest clients `src` (a Rust file) makes, as `{line, made, noProxy}`:
 * where, how (`Client::builder` …) and whether it takes no proxy.
 */
export function clientsIn(src) {
  const code = codeOnly(src, "rs");
  const found = [];
  const add = (m, end) => {
    const made = m[1];
    const noProxy = made.endsWith("builder") || made.startsWith("ClientBuilder::new") ? /\.\s*no_proxy\s*\(\s*\)/.test(chainAt(code, end)) : false;
    found.push({ at: m.index, line: code.slice(0, m.index).split("\n").length, made, noProxy });
  };
  const qualified = [...code.matchAll(QUALIFIED)];
  for (const m of qualified) add(m, m.index + m[0].length);
  if (importsClient(code)) {
    // `reqwest::Client::new()` holds an unqualified match too: counted once
    const inQualified = (m) => qualified.some((q) => q.index <= m.index && m.index < q.index + q[0].length);
    for (const m of code.matchAll(UNQUALIFIED)) if (!inQualified(m)) add(m, m.index + m[0].length);
  }
  return found.sort((a, b) => a.at - b.at).map(({ line, made, noProxy }) => ({ line, made, noProxy }));
}

function rustFiles(dir, out = []) {
  if (!existsSync(dir)) return out;
  if (!statSync(dir).isDirectory()) {
    if (dir.endsWith(".rs")) out.push(dir);
    return out;
  }
  for (const name of readdirSync(dir).sort()) {
    if (name === "node_modules" || name === "target" || name.startsWith(".")) continue;
    rustFiles(join(dir, name), out);
  }
  return out;
}

/** The check over the tree at `root`: `{problems, notes}`. */
export function checkHttpClients(root, outbound = OUTBOUND) {
  const problems = [];
  const listed = new Map(outbound.map((entry) => [entry.file, entry]));
  const proxied = new Map();
  let total = 0;
  let noProxy = 0;
  for (const path of ROOTS.flatMap((dir) => rustFiles(join(root, dir)))) {
    const file = relative(root, path).split(sep).join("/");
    for (const client of clientsIn(readFileSync(path, "utf8"))) {
      total++;
      if (client.noProxy) noProxy++;
      else proxied.set(file, [...(proxied.get(file) ?? []), client]);
    }
  }
  for (const [file, clients] of proxied) {
    const entry = listed.get(file);
    if (!entry) {
      for (const c of clients) problems.push(`${file}:${c.line}: \`${c.made}()\` takes a proxy from the environment`);
    } else if (clients.length > entry.clients) {
      const lines = clients.map((c) => c.line).join(", ");
      problems.push(`${file}: ${clients.length} clients take a proxy (lines ${lines}), OUTBOUND lists ${entry.clients}`);
    }
  }
  for (const entry of outbound) {
    const found = proxied.get(entry.file)?.length ?? 0;
    if (!existsSync(join(root, entry.file))) problems.push(`OUTBOUND lists ${entry.file}, which is no longer here: drop the entry`);
    else if (found < entry.clients) {
      problems.push(`OUTBOUND lists ${entry.clients} clients in ${entry.file}, which has ${found}: ${found ? `lower it to ${found}` : "drop the entry"}`);
    }
  }
  const outboundCount = total - noProxy;
  const notes = [`${total} reqwest clients under ${ROOTS.join(", ")}: ${noProxy} take no proxy, ${outboundCount} outbound in ${proxied.size} listed files`];
  return { problems, notes };
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const { problems, notes } = checkHttpClients(root);
  if (problems.length) {
    console.error(`http clients: ${problems.length} problem(s)`);
    for (const p of problems) console.error(`  - ${p}`);
    console.error(
      "\nA client for this computer's server, an agent's bridge or a hub takes no proxy: build it with " +
        "`reqwest::Client::builder().no_proxy()`, so a proxy named by HTTP_PROXY, HTTPS_PROXY or ALL_PROXY is never handed " +
        "its token. A client that goes out to an address the user chose keeps the user's proxy: list its file in OUTBOUND " +
        "(scripts/check-http-clients.mjs), with why.",
    );
    process.exit(1);
  }
  console.log("http clients: ok");
  for (const note of notes) console.log(`  ${note}`);
}
