// Tests for scripts/check-http-clients.mjs: `node --test scripts/check-http-clients.test.mjs`.
//
// The client finder over made-up Rust, and the whole check over small
// made-up trees with a made-up OUTBOUND. The real thing is
// `pnpm check:http-clients`.

import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, describe, test } from "node:test";
import { chainAt, checkHttpClients, clientsIn } from "./check-http-clients.mjs";

describe("clients in a file", () => {
  test("a builder chain with and without `.no_proxy()`", () => {
    const src = [
      "let a = reqwest::Client::builder()",
      "    .timeout(T)",
      "    .no_proxy()",
      "    .build()?;",
      'let b = reqwest::Client::builder().timeout(T).build().map_err(|e| format!("{e}"))?;',
    ].join("\n");
    assert.deepEqual(clientsIn(src), [
      { line: 1, made: "Client::builder", noProxy: true },
      { line: 5, made: "Client::builder", noProxy: false },
    ]);
  });

  test("`new()` and `default()` always take a proxy", () => {
    const src = "let a = reqwest::Client::new();\nlet b = reqwest::Client::default();\nlet c = reqwest::ClientBuilder::new().no_proxy().build();";
    assert.deepEqual(
      clientsIn(src).map((c) => [c.made, c.noProxy]),
      [
        ["Client::new", false],
        ["Client::default", false],
        ["ClientBuilder::new", true],
      ],
    );
  });

  test("the chain ends at `.build()` or with its expression", () => {
    // a `.no_proxy()` after the client is built, or in the next statement, is another client's
    assert.equal(clientsIn("let a = reqwest::Client::builder().build(); let b = x.no_proxy();")[0].noProxy, false);
    assert.equal(clientsIn("f(reqwest::Client::builder().timeout(T), y.no_proxy());")[0].noProxy, false);
    // passed to a function unbuilt, inside a closure, with nested calls
    assert.equal(clientsIn("let c = client(reqwest::Client::builder().for_updates());")[0].noProxy, false);
    const closure = "HTTP.get_or_init(|| { reqwest::Client::builder().redirect(Policy::custom(|a| a.stop())).no_proxy().build().ok() })";
    assert.equal(clientsIn(closure)[0].noProxy, true);
    // a string is skipped whole
    assert.equal(clientsIn('reqwest::Client::builder().user_agent("a;b)").no_proxy().build()')[0].noProxy, true);
    assert.equal(chainAt("x.no_proxy().build().ok();", 0), "x.no_proxy().build()");
  });

  test("comments are not code", () => {
    const src = "/// Unlike `reqwest::Client::new()`, this takes no proxy.\n// reqwest::Client::builder().build()\nfn f() {}";
    assert.deepEqual(clientsIn(src), []);
    assert.equal(clientsIn("let a = reqwest::Client::builder() /* .no_proxy() */ .build();")[0].noProxy, false);
  });

  test("unqualified, only where reqwest's `Client` is imported", () => {
    assert.deepEqual(clientsIn("let c = Client::new(dir, env);\nlet d = Client::new();"), []);
    const imported = "use reqwest::{header, Client};\nlet d = Client::new();\nlet e = Client::builder().no_proxy().build();";
    assert.deepEqual(
      clientsIn(imported).map((c) => [c.line, c.made, c.noProxy]),
      [
        [2, "Client::new", false],
        [3, "Client::builder", true],
      ],
    );
    assert.equal(clientsIn("use reqwest::Client;\nlet d = Client::default();").length, 1);
    // a qualified match is not counted again as an unqualified one
    assert.equal(clientsIn("use reqwest::Client;\nlet d = reqwest::Client::new();").length, 1);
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
      "desktop/src-tauri/src/updater.rs": proxied,
    });
    const outbound = [
      { file: "crates/b/src/hook.rs", clients: 2, why: "webhooks" },
      { file: "desktop/src-tauri/src/updater.rs", clients: 1, why: "updates" },
    ];
    const { problems, notes } = checkHttpClients(root, outbound);
    assert.deepEqual(problems, []);
    assert.match(notes[0], /^4 reqwest clients under crates, desktop: 1 take no proxy, 3 outbound in 2 listed files$/);
  });

  test("an unlisted client that takes a proxy is a problem, with where", () => {
    const root = tree({ "crates/a/src/lib.rs": loopback + proxied, "crates/a/tests/t.rs": "let h = reqwest::Client::new();" });
    const { problems } = checkHttpClients(root, []);
    assert.deepEqual(problems, [
      "crates/a/src/lib.rs:2: `Client::builder()` takes a proxy from the environment",
      "crates/a/tests/t.rs:1: `Client::new()` takes a proxy from the environment",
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
});
