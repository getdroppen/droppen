// Tests for scripts/check-http-clients.mjs: `node --test scripts/check-http-clients.test.mjs`.
//
// The client finder over made-up Rust, the whole check over small made-up
// trees with a made-up OUTBOUND, and the script run through a symbolic link.
// The real thing is `pnpm check:http-clients`.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { after, describe, test } from "node:test";
import { chainAt, checkHttpClients, clientsIn } from "./check-http-clients.mjs";

/** `[made, noProxy]` of each client in `src`. */
const made = (src) => clientsIn(src).map((c) => [c.made, c.noProxy]);

describe("reqwest clients in a file", () => {
  test("a builder chain with and without `.no_proxy()`", () => {
    const src = [
      "let a = reqwest::Client::builder()",
      "    .timeout(T)",
      "    .no_proxy()",
      "    .build()?;",
      'let b = reqwest::Client::builder().timeout(T).build().map_err(|e| format!("{e}"))?;',
    ].join("\n");
    assert.deepEqual(clientsIn(src), [
      { line: 1, made: "reqwest::Client::builder", noProxy: true, off: ".no_proxy()" },
      { line: 5, made: "reqwest::Client::builder", noProxy: false, off: ".no_proxy()" },
    ]);
  });

  test("`new()` and `default()` always take a proxy, called or passed on", () => {
    const src = [
      "let a = reqwest::Client::new();",
      "let b = reqwest::Client::default();",
      "let c = reqwest::ClientBuilder::new().no_proxy().build();",
      "let d = given.unwrap_or_else(reqwest::Client::new);",
      "let e = reqwest::blocking::Client::new();",
    ].join("\n");
    assert.deepEqual(made(src), [
      ["reqwest::Client::new", false],
      ["reqwest::Client::default", false],
      ["reqwest::ClientBuilder::new", true],
      ["reqwest::Client::new", false],
      ["reqwest::Client::new", false],
    ]);
  });

  test("`reqwest::get` and `reqwest::blocking::get` send on a client made as it comes", () => {
    assert.deepEqual(made('let page = reqwest::get(url).await?;\nlet page = reqwest::blocking::get("http://127.0.0.1:1/")?;'), [
      ["reqwest::get", false],
      ["reqwest::get", false],
    ]);
    // a type or module named like it is not the function
    assert.deepEqual(made("let m = reqwest::Method::GET; let n = reqwest::get_thing;"), []);
  });

  test("the chain ends at `.build()` or with its expression", () => {
    // a `.no_proxy()` after the client is built, or in the next statement, is another client's
    assert.equal(clientsIn("let a = reqwest::Client::builder().build(); let b = x.no_proxy();")[0].noProxy, false);
    assert.equal(clientsIn("f(reqwest::Client::builder().timeout(T), y.no_proxy());")[0].noProxy, false);
    // so a chain that goes on in a later statement is reported (chain it in one expression)
    assert.equal(clientsIn("let b = reqwest::Client::builder(); let c = b.no_proxy().build();")[0].noProxy, false);
    // passed to a function unbuilt, inside a closure, with nested calls
    assert.equal(clientsIn("let c = client(reqwest::Client::builder().for_updates());")[0].noProxy, false);
    const closure = "HTTP.get_or_init(|| { reqwest::Client::builder().redirect(Policy::custom(|a| a.stop())).no_proxy().build().ok() })";
    assert.equal(clientsIn(closure)[0].noProxy, true);
    // a string is skipped whole
    assert.equal(clientsIn('reqwest::Client::builder().user_agent("a;b)").no_proxy().build()')[0].noProxy, true);
    assert.equal(chainAt("x.no_proxy().build().ok();", 0), "x.no_proxy().build()");
  });

  test("comments are not code", () => {
    const src = "/// Unlike `reqwest::Client::new()` or `reqwest::get`, this takes no proxy.\n// reqwest::Client::builder().build()\nfn f() {}";
    assert.deepEqual(clientsIn(src), []);
    assert.equal(clientsIn("let a = reqwest::Client::builder() /* .no_proxy() */ .build();")[0].noProxy, false);
  });

  test("unqualified, in any file that names reqwest", () => {
    // another crate's `Client` in a file that does not
    assert.deepEqual(made("let c = Client::new(dir, env);\nlet d = Client::new();"), []);
    // in one that does, whatever its `use` looks like; `new` with arguments is not reqwest's
    const src = "use reqwest::{header::{HeaderMap, HeaderValue}, Client};\nlet d = Client::new();\nlet e = Client::builder().no_proxy().build();\nlet f = Client::new(dir);";
    assert.deepEqual(
      clientsIn(src).map((c) => [c.line, c.made, c.noProxy]),
      [
        [2, "reqwest::Client::new", false],
        [3, "reqwest::Client::builder", true],
      ],
    );
    assert.deepEqual(made("fn f(c: &reqwest::Client) {}\nlet d = Client::default();"), [["reqwest::Client::default", false]]);
    // a qualified match is not counted again as an unqualified one
    assert.equal(clientsIn("use reqwest::Client;\nlet d = reqwest::Client::new();").length, 1);
  });

  test("the names `use` and `type` give", () => {
    assert.deepEqual(made("use reqwest::Client as Http;\nlet a = Http::new();\nlet b = Http::builder().no_proxy().build();"), [
      ["reqwest::Client::new", false],
      ["reqwest::Client::builder", true],
    ]);
    assert.deepEqual(made("use reqwest::{blocking::{Client as Blocking, get as fetch}};\nlet a = Blocking::new();\nlet b = fetch(url)?;"), [
      ["reqwest::Client::new", false],
      ["reqwest::get", false],
    ]);
    assert.deepEqual(made("type Http = reqwest::Client;\nlet a = Http::new();"), [["reqwest::Client::new", false]]);
    // a glob brings the functions in; a call of another `get` (a method, a path, a definition) is not one
    assert.deepEqual(made("use reqwest::*;\nfn get(x: u8) {}\nlet a = get(url);\nlet b = map.get(k); let c = self::get(1);"), [
      ["reqwest::get", false],
    ]);
    assert.deepEqual(made("use reqwest::get;\nlet a = get(url).await?;"), [["reqwest::get", false]]);
  });

  test("paths from a module imported from the crate, or from the crate renamed", () => {
    assert.deepEqual(made("use reqwest::blocking;\nlet a = blocking::Client::new();\nlet b = blocking::get(url)?;"), [
      ["reqwest::Client::new", false],
      ["reqwest::get", false],
    ]);
    assert.deepEqual(made("use reqwest::blocking::{self as b, Client};\nlet a = b::Client::builder().no_proxy().build();"), [
      ["reqwest::Client::builder", true],
    ]);
    assert.deepEqual(made("use reqwest as r;\nlet a = r::Client::new();\nlet b = r::blocking::get(url)?;"), [
      ["reqwest::Client::new", false],
      ["reqwest::get", false],
    ]);
    assert.deepEqual(made("extern crate reqwest as r;\nlet a = r::Client::builder().no_proxy().build();"), [["reqwest::Client::builder", true]]);
    // a module of another crate is not the crate's, in a file that names it all the same
    assert.deepEqual(made("use droppen_client::session;\nfn f(h: &reqwest::Client) {}\nlet a = session::Client::new();"), []);
  });
});

describe("ureq agents in a file", () => {
  test("a configuration with and without `.proxy(None)`", () => {
    const src = [
      "let a: ureq::Agent = ureq::Agent::config_builder().max_redirects(0).proxy(None).build().into();",
      "let b: ureq::Agent = ureq::Agent::config_builder().max_redirects(0).build().into();",
      "let c = ureq::config::Config::builder().proxy(Some(p)).build();",
    ].join("\n");
    assert.deepEqual(clientsIn(src), [
      { line: 1, made: "ureq::Agent::config_builder", noProxy: true, off: ".proxy(None)" },
      { line: 2, made: "ureq::Agent::config_builder", noProxy: false, off: ".proxy(None)" },
      { line: 3, made: "ureq::Config::builder", noProxy: false, off: ".proxy(None)" },
    ]);
  });

  test("an agent made as it comes, and the crate's own request functions", () => {
    const src = [
      "use ureq::Agent;",
      "let a = ureq::Agent::new_with_defaults();",
      "let b = Agent::new_with_config(ureq::config::Config::default());",
      'let c = ureq::get("http://127.0.0.1:1/").call()?;',
      "let d = ureq::post(url).send(body)?;",
      "let e = ureq::agent();",
      "let f = http::Request::get(url).body(())?.with_default_agent().call()?;",
    ].join("\n");
    assert.deepEqual(made(src), [
      ["ureq::Agent::new_with_defaults", false],
      ["ureq::Config::default", false],
      ["ureq::get", false],
      ["ureq::post", false],
      ["ureq::agent", false],
      [".with_default_agent()", false],
    ]);
    // `Agent::config_builder()` unqualified counts in a file that names ureq, not in one that does not
    assert.deepEqual(made("use ureq::Agent;\nlet a = Agent::config_builder().proxy(None).build();"), [["ureq::Agent::config_builder", true]]);
    assert.deepEqual(made("let a = Agent::config_builder().build(); let r = x.with_default_agent();"), []);
  });

  test("a path from `use ureq::config;`", () => {
    assert.deepEqual(made("use ureq::config;\nlet a = config::Config::builder().build();\nlet b = config::Config::builder().proxy(None).build();"), [
      ["ureq::Config::builder", false],
      ["ureq::Config::builder", true],
    ]);
  });
});

describe("the whole check", () => {
  const roots = [];
  after(() => roots.forEach((root) => rmSync(root, { recursive: true, force: true })));
  const tree = (files) => {
    const root = mkdtempSync(join(tmpdir(), "check-http-clients-"));
    roots.push(root);
    for (const [path, text] of Object.entries(files)) {
      mkdirSync(dirname(join(root, path)), { recursive: true });
      writeFileSync(join(root, path), text);
    }
    return root;
  };
  const loopback = "let c = reqwest::Client::builder().no_proxy().build();\n";
  const proxied = "let c = reqwest::Client::builder().build();\n";

  test("clients that take no proxy, and listed outbound ones, pass", () => {
    const root = tree({
      "crates/a/src/lib.rs": loopback,
      "crates/b/src/hook.rs": proxied + proxied,
      "crates/a/target/debug/build/x.rs": proxied,
      "desktop/core/src/server.rs": "let a: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();\n",
      "desktop/src-tauri/src/updater.rs": proxied,
    });
    const outbound = [
      { file: "crates/b/src/hook.rs", clients: 2, why: "webhooks" },
      { file: "desktop/src-tauri/src/updater.rs", clients: 1, why: "updates" },
    ];
    const { problems, notes } = checkHttpClients(root, outbound);
    assert.deepEqual(problems, []);
    assert.equal(notes[0], "5 reqwest and ureq clients under crates, desktop: 2 take no proxy, 3 outbound in 2 listed files");
  });

  test("an unlisted client that takes a proxy is a problem, with where and what keeps it off", () => {
    const root = tree({
      "crates/a/src/lib.rs": loopback + proxied,
      "crates/a/tests/t.rs": "let h = reqwest::get(url);",
      "desktop/core/src/x.rs": "let a: ureq::Agent = ureq::Agent::config_builder().build().into();",
    });
    const { problems } = checkHttpClients(root, []);
    assert.deepEqual(problems, [
      "crates/a/src/lib.rs:2: `reqwest::Client::builder` takes a proxy from the environment (`.no_proxy()` keeps it off)",
      "crates/a/tests/t.rs:1: `reqwest::get` takes a proxy from the environment (`.no_proxy()` keeps it off)",
      "desktop/core/src/x.rs:1: `ureq::Agent::config_builder` takes a proxy from the environment (`.proxy(None)` keeps it off)",
    ]);
  });

  test("OUTBOUND's numbers are exact, and its files are there", () => {
    const root = tree({ "crates/b/src/hook.rs": proxied + proxied, "crates/c/src/chat.rs": proxied });
    const { problems } = checkHttpClients(root, [
      { file: "crates/b/src/hook.rs", clients: 1, why: "webhooks" },
      { file: "crates/c/src/chat.rs", clients: 2, why: "chats" },
      { file: "crates/d/src/gone.rs", clients: 1, why: "gone" },
    ]);
    assert.deepEqual(problems, [
      "crates/b/src/hook.rs: 2 clients take a proxy (lines 1, 2), OUTBOUND lists 1",
      "OUTBOUND lists 2 clients in crates/c/src/chat.rs, which has 1: lower it to 1",
      "OUTBOUND lists crates/d/src/gone.rs, which is no longer here: drop the entry",
    ]);
    const fixed = tree({ "crates/c/src/chat.rs": loopback });
    assert.deepEqual(checkHttpClients(fixed, [{ file: "crates/c/src/chat.rs", clients: 1, why: "chats" }]).problems, [
      "OUTBOUND lists 1 clients in crates/c/src/chat.rs, which has 0: drop the entry",
    ]);
  });

  test("run through a symbolic link, it still checks (and fails)", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const root = tree({ "crates/a/src/lib.rs": "let h = reqwest::Client::new();\n" });
    mkdirSync(join(root, "scripts"));
    for (const name of ["check-http-clients.mjs", "check-open-boundary.mjs"]) cpSync(join(here, name), join(root, "scripts", name));
    const linked = mkdtempSync(join(tmpdir(), "check-http-clients-link-"));
    roots.push(linked);
    symlinkSync(root, join(linked, "repo"));
    const run = spawnSync(process.execPath, [join(linked, "repo", "scripts", "check-http-clients.mjs")], { encoding: "utf8" });
    assert.equal(run.status, 1, run.stdout + run.stderr);
    assert.match(run.stderr, /crates\/a\/src\/lib\.rs:1: `reqwest::Client::new`/);
  });
});
