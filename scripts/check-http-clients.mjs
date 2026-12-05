#!/usr/bin/env node
/**
 * Every HTTP client the repository builds takes no proxy from the
 * environment, unless {@link OUTBOUND} lists it. reqwest and ureq both read
 * `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` (either case) unless told not
 * to, and most clients here talk to this computer's own server, an agent's
 * bridge or a hub the agent's websocket reaches directly: a proxy would be
 * handed the bearer token those requests carry, and could not reach a
 * loopback address anyway. A client that goes out to an address the user
 * chose (a webhook, a chat provider, an update server) keeps the user's
 * proxy, and is listed with why.
 *
 * From the Rust sources under {@link ROOTS}, comments left out, every way
 * {@link LIBRARIES} names of making a client or sending on a default one:
 * - a builder (`reqwest::Client::builder()`, `ureq::Agent::config_builder()`
 *   …) takes no proxy when its chain, up to its `.build()` or the end of the
 *   expression, says so: `.no_proxy()` for reqwest, `.proxy(None)` for ureq;
 * - a client made as it comes (`reqwest::Client::new()`, `Client::default()`,
 *   `ureq::Agent::new_with_defaults()`, as a call or as a function passed on)
 *   and the crates' own request functions (`reqwest::get`,
 *   `reqwest::blocking::get`, `ureq::get` …, `.with_default_agent()`) always
 *   take one.
 * Qualified or not: in a file that names the crate, `Client::new()` and the
 * like count unqualified, and so do the names its `use` declarations give
 * (`use reqwest::Client as Http`, nested braces, `*`) and its `type` aliases.
 * A path may also start at a module the file imports from the crate
 * (`use reqwest::blocking;` then `blocking::get`) or at the crate under
 * another name (`use reqwest as r;`).
 *
 * {@link OUTBOUND} gives each listed file its exact number of clients that
 * take a proxy: one more is a problem (list it, with why, or keep it off the
 * proxy), and so is one fewer (lower the number).
 *
 * What it does not see, as a check that reads text and not types:
 * - a client made through `Default` with its type inferred
 *   (`.build().unwrap_or_default()`, a field of a `#[derive(Default)]`);
 * - the callers of a function that returns a client which takes a proxy: the
 *   client counts once, where it is built, so such a function (OUTBOUND's
 *   `no_redirect_client`) is for what its listing says, never for a loopback
 *   address;
 * - a crate reached through a re-export or a macro.
 * And what it reports that is fine:
 * - a builder whose chain goes on in a later statement (`let b =
 *   …builder(); b.no_proxy()…`; chain it in one expression), or holds a
 *   character literal such as `')'`, which can end the chain early;
 * - such a call spelled out inside a string;
 * - in a file that names ureq, the file's own `Agent` or `Config`
 *   (`Config::default()`), counted as ureq's.
 *
 *   node scripts/check-http-clients.mjs        (pnpm check:http-clients)
 */
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { codeOnly } from "./check-open-boundary.mjs";

/** Where the Rust sources are: the server's workspace and the desktop app's. */
export const ROOTS = ["crates", "desktop"];

/**
 * The HTTP client crates the repository builds clients with:
 * - `off`: what in a builder's chain keeps the client off the proxy;
 * - `builders`: `Type: [method]` that start a configuration;
 * - `asItComes`: `Type: [method]` that make a client with the environment's proxy;
 * - `functions`: the crate's own functions that send on a client made as it comes;
 * - `methods`: methods (on any value) that do the same.
 * The hyper-util client (`droppen-workbench`) reads no proxy variables.
 */
export const LIBRARIES = [
  {
    crate: "reqwest",
    off: { text: ".no_proxy()", re: /\.\s*no_proxy\s*\(\s*\)/ },
    builders: { Client: ["builder"], ClientBuilder: ["new", "default"] },
    asItComes: { Client: ["new", "default"] },
    functions: ["get"],
    methods: [],
  },
  {
    crate: "ureq",
    off: { text: ".proxy(None)", re: /\.\s*proxy\s*\(\s*None\s*\)/ },
    builders: { Agent: ["config_builder"], Config: ["builder"] },
    asItComes: { Agent: ["new_with_defaults"], Config: ["default"] },
    functions: ["get", "post", "put", "delete", "head", "options", "patch", "trace", "connect", "agent"],
    methods: ["with_default_agent"],
  },
];

/**
 * Clients that take the user's proxy, because they go out to an address the
 * user (or the hub's operator) chose rather than to this computer: each file,
 * how many such clients it builds, and why. Keep it short.
 */
export const OUTBOUND = [
  {
    file: "crates/droppen-base/src/outbound.rs",
    clients: 1,
    why: "`no_redirect_client`, for the webhooks only (Bark, Web Push) to the endpoints the user configured; its callers are not counted, so it is never for a loopback address",
  },
  { file: "crates/droppen-drive/src/chats/mod.rs", clients: 1, why: "the chat provider the user configured" },
  {
    file: "crates/droppen-drive/src/mcp/mod.rs",
    clients: 2,
    why: "the extra MCP servers the user configured away from this computer, at their URLs: the connectivity checks, and the loopback proxy's requests to them (one on this computer takes no proxy)",
  },
  { file: "crates/droppen-plugins/src/routes.rs", clients: 1, why: "a plugin's fetch, to the address it names" },
  { file: "crates/droppen-devkit/examples/rottest.rs", clients: 1, why: "an opt-in, by-hand run against a real hub, never run by CI" },
  // The update manifest, archive and release notes, and the test that the
  // same configuration refuses plain http before connecting.
  { file: "desktop/src-tauri/src/updater.rs", clients: 2, why: "the update server, and the test of that client's https-only rule" },
];

const escape = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const either = (names) => names.map(escape).join("|");
/** A type's method as a call with no arguments, or as a function passed on. */
const NO_ARGUMENTS = String.raw`(?=\s*\(\s*\)|(?!\s*\())`;

/**
 * `code` with every `use` declaration (one that starts its line) blanked,
 * lines kept, and the declarations' paths.
 */
function withoutUses(code) {
  const uses = [];
  const rest = code.replace(/^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?use\s+([^;]*);/gm, (whole, path) => {
    uses.push(path.replace(/\s+/g, " ").trim());
    return whole.replace(/[^\n]/g, " ");
  });
  return { rest, uses };
}

/**
 * The names a file has for `lib`'s crate, modules, types and functions:
 * - `crates`: the crate's own name and those `use crate as X` gives;
 * - `modules`: the crate's modules its `use` declarations bring in
 *   (`use reqwest::blocking;`, `{self as b}`), for a path that starts there;
 * - `types` and `functions`: maps from the name in the file to the crate's
 *   own. In a file that names the crate, its types count under their own
 *   names; the `use` declarations of the crate (`uses`, any nesting) add
 *   their aliases and functions, and `type X = crate::…::Client;` its aliases.
 */
function namesFor(lib, code, uses) {
  const crates = new Set([lib.crate]);
  const modules = new Set();
  const types = new Map();
  const functions = new Map();
  const typeNames = [...new Set([...Object.keys(lib.builders), ...Object.keys(lib.asItComes)])];
  if (new RegExp(`\\b${lib.crate}\\b`).test(code)) for (const name of typeNames) types.set(name, name);
  for (const path of uses) {
    const alias = path.match(new RegExp(`^(?:::)?${lib.crate}\\s+as\\s+(\\w+)$`));
    if (alias) crates.add(alias[1]);
  }
  for (const m of code.matchAll(new RegExp(`\\bextern\\s+crate\\s+${lib.crate}\\s+as\\s+(\\w+)\\s*;`, "g"))) crates.add(m[1]);
  for (const path of uses.filter((p) => new RegExp(`^(?:::)?(?:${either([...crates])})::`).test(p))) {
    for (const m of path.matchAll(/(?<=::|\{|,)\s*([a-z_][a-z0-9_]*)(?:\s+as\s+(\w+))?\s*(?=[,}]|$)/g)) {
      if (!lib.functions.includes(m[1]) && m[1] !== "self") modules.add(m[2] ?? m[1]);
    }
    for (const m of path.matchAll(/\b([a-z_][a-z0-9_]*)::\{[^{}]*?\bself\b(?:\s+as\s+(\w+))?/g)) modules.add(m[2] ?? m[1]);
    for (const m of path.matchAll(new RegExp(`\\b(${either(typeNames)})\\s+as\\s+(\\w+)`, "g"))) types.set(m[2], m[1]);
    for (const m of path.matchAll(new RegExp(`\\b(${either(lib.functions)})\\b(?:\\s+as\\s+(\\w+))?\\s*(?=[,}]|$)`, "g"))) {
      functions.set(m[2] ?? m[1], m[1]);
    }
    if (/(?:::|\{|,)\s*\*\s*(?=[,}]|$)/.test(path)) for (const name of lib.functions) functions.set(name, name);
  }
  const typeAlias = new RegExp(`\\btype\\s+(\\w+)\\s*=\\s*(?:::)?${lib.crate}::(?:[a-z_]+::)?(${either(typeNames)})\\s*;`, "g");
  for (const m of code.matchAll(typeAlias)) types.set(m[1], m[2]);
  return { crates, modules, types, functions };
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
 * The HTTP clients `src` (a Rust file) makes, as `{line, made, noProxy, off}`:
 * where, how (`reqwest::Client::builder`, `ureq::get` …), whether it takes no
 * proxy, and what would keep it off one.
 */
export function clientsIn(src) {
  const code = codeOnly(src, "rs");
  const { rest, uses } = withoutUses(code);
  const found = [];
  const add = (at, lib, made, chainFrom) => {
    const noProxy = chainFrom === null ? false : lib.off.re.test(chainAt(rest, chainFrom));
    found.push({ at, line: code.slice(0, at).split("\n").length, made, noProxy, off: lib.off.text });
  };
  for (const lib of LIBRARIES) {
    const { crates, modules, types, functions } = namesFor(lib, code, uses);
    // A path from the crate (any name it goes by, one module deep) or from a module imported from it.
    const fromModule = modules.size ? `|(?<![\\w:])(?:${either([...modules])})::` : "";
    const path = `(?:(?<!\\w)(?:${either([...crates])})::(?:[a-z_]+::)?${fromModule})`;
    const kind = (type, method) =>
      lib.builders[type]?.includes(method) ? "builder" : lib.asItComes[type]?.includes(method) ? "asItComes" : null;
    const typeMatch = (m, type, method) => {
      const how = kind(type, method);
      if (how) add(m.index, lib, `${lib.crate}::${type}::${method}`, how === "builder" ? m.index + m[0].length : null);
    };
    const typeNames = [...new Set([...Object.keys(lib.builders), ...Object.keys(lib.asItComes)])];
    const qualified = new RegExp(`${path}(${either(typeNames)})::(\\w+)\\b${NO_ARGUMENTS}`, "g");
    for (const m of rest.matchAll(qualified)) typeMatch(m, m[1], m[2]);
    if (types.size) {
      const bare = new RegExp(`(?<![\\w:])(${either([...types.keys()])})::(\\w+)\\b${NO_ARGUMENTS}`, "g");
      for (const m of rest.matchAll(bare)) typeMatch(m, types.get(m[1]), m[2]);
    }
    for (const m of rest.matchAll(new RegExp(`${path}(${either(lib.functions)})\\b(?!\\s*::)`, "g"))) {
      add(m.index, lib, `${lib.crate}::${m[1]}`, null);
    }
    if (functions.size) {
      const called = new RegExp(`(?<![\\w.:])(?<!\\bfn\\s+)(${either([...functions.keys()])})\\s*\\(`, "g");
      for (const m of rest.matchAll(called)) add(m.index, lib, `${lib.crate}::${functions.get(m[1])}`, null);
    }
    if (lib.methods.length && types.size) {
      for (const m of rest.matchAll(new RegExp(`\\.\\s*(${either(lib.methods)})\\s*\\(`, "g"))) add(m.index, lib, `.${m[1]}()`, null);
    }
  }
  return found.sort((a, b) => a.at - b.at).map(({ line, made, noProxy, off }) => ({ line, made, noProxy, off }));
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
      for (const c of clients) problems.push(`${file}:${c.line}: \`${c.made}\` takes a proxy from the environment (\`${c.off}\` keeps it off)`);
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
  const crates = LIBRARIES.map((lib) => lib.crate).join(" and ");
  const notes = [`${total} ${crates} clients under ${ROOTS.join(", ")}: ${noProxy} take no proxy, ${total - noProxy} outbound in ${proxied.size} listed files`];
  return { problems, notes };
}

/** Whether this file is the one node was asked to run, symbolic links resolved on both sides. */
function isMain() {
  try {
    return realpathSync(process.argv[1] ?? "") === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

if (isMain()) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const { problems, notes } = checkHttpClients(root);
  if (problems.length) {
    console.error(`http clients: ${problems.length} problem(s)`);
    for (const p of problems) console.error(`  - ${p}`);
    console.error(
      "\nA client for this computer's server, an agent's bridge or a hub takes no proxy: build it with " +
        "`reqwest::Client::builder().no_proxy()` or `ureq::Agent::config_builder().proxy(None)`, so a proxy named by " +
        "HTTP_PROXY, HTTPS_PROXY or ALL_PROXY is never handed its token. A client that goes out to an address the user " +
        "chose keeps the user's proxy: list its file in OUTBOUND (scripts/check-http-clients.mjs), with why.",
    );
    process.exit(1);
  }
  console.log("http clients: ok");
  for (const note of notes) console.log(`  ${note}`);
}
